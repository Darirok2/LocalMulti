use crate::inspector::hex_encode;
use crate::session::SessionManager;
use localmulti_protocol::ipc::{
    IpcCommand, IpcEnvelope, IpcEvent, IpcPayload, IpcResponse, IpcWireMessage,
};
use localmulti_protocol::PROTOCOL_VERSION;
use rand::RngCore;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_IPC_LINE_BYTES: usize = 128 * 1024;
const CLIENT_OUT_QUEUE_CAP: usize = 512;
const NO_CLIENT_GRACE: Duration = Duration::from_secs(1);

struct ConnectedClient {
    tx: SyncSender<String>,
    authenticated: bool,
}

enum ClientMessage {
    Inbound { client_id: u64, line: String },
    TooLong { client_id: u64 },
    Disconnected { client_id: u64 },
}

enum AsyncWorkDone {
    SendResponse {
        client_id: u64,
        response: Box<IpcResponse>,
    },
    CommitWorkshopPack {
        client_id: u64,
        id: u64,
        app_id: String,
        workshop_id: String,
        title: String,
        result: Result<(std::path::PathBuf, String, u64), String>,
    },
    CommitModSync {
        client_id: u64,
        id: u64,
        result: Result<
            (
                String,
                String,
                localmulti_protocol::ModManifest,
                Vec<String>,
            ),
            String,
        >,
    },
}

fn spawn_async_download(
    tx: Sender<AsyncWorkDone>,
    client_id: u64,
    id: u64,
    prep: Result<crate::session::PreparedSingleDownload, String>,
) {
    match prep {
        Ok(job) => {
            std::thread::spawn(move || {
                let response = match job.execute() {
                    Ok(path) => IpcResponse::success(id, Some(IpcPayload::PathValue { path })),
                    Err(e) => IpcResponse::failure(id, e),
                };
                let _ = tx.send(AsyncWorkDone::SendResponse {
                    client_id,
                    response: Box::new(response),
                });
            });
        }
        Err(e) => {
            let _ = tx.send(AsyncWorkDone::SendResponse {
                client_id,
                response: Box::new(IpcResponse::failure(id, e)),
            });
        }
    }
}

pub fn run_daemon_loop(manager: SessionManager) -> Result<(), String> {
    run_daemon_loop_with_stdin_watch(manager, false)
}

pub fn run_daemon_loop_with_stdin_watch(
    mut manager: SessionManager,
    watch_stdin: bool,
) -> Result<(), String> {
    let mut token_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut token_bytes);
    let token = hex_encode(&token_bytes);

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Не удалось открыть локальный IPC-сокет: {e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("Ошибка настройки nonblocking IPC: {e}"))?;

    let ipc_port = listener
        .local_addr()
        .map_err(|e| format!("Ошибка получения порта IPC: {e}"))?
        .port();

    let mesh_port_pref = manager.local_session_port().saturating_add(50);
    let mut lan_mesh = localmulti_lan_mesh::LanMeshServer::start(
        &format!("0.0.0.0:{mesh_port_pref}"),
        manager.snapshot().player_name,
    )
    .or_else(|_| {
        localmulti_lan_mesh::LanMeshServer::start("0.0.0.0:0", manager.snapshot().player_name)
    })
    .ok();
    let shim_endpoint = lan_mesh
        .as_ref()
        .map(|m| m.ipc_endpoint().to_string())
        .unwrap_or_default();
    let shim_token = lan_mesh
        .as_ref()
        .map(|m| m.ipc_token().to_string())
        .unwrap_or_default();
    let shim_mesh_port = lan_mesh.as_ref().map(|m| m.mesh_addr().port()).unwrap_or(0);

    let ready_line = format!(
        "LOCALMULTI_READY {{\"port\":{},\"token\":\"{}\",\"pid\":{},\"shimEndpoint\":\"{}\",\"shimToken\":\"{}\",\"shimMeshPort\":{}}}",
        ipc_port,
        token,
        std::process::id(),
        shim_endpoint,
        shim_token,
        shim_mesh_port
    );
    {
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "{ready_line}");
        let _ = stdout.flush();
    }

    let parent_gone = Arc::new(AtomicBool::new(false));
    if watch_stdin {
        let gone_flag = Arc::clone(&parent_gone);
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 64];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        gone_flag.store(true, Ordering::Relaxed);
                        break;
                    }
                    Ok(_) => {}
                }
            }
        });
    }

    let (cmd_tx, cmd_rx) = mpsc::channel::<ClientMessage>();
    let (async_tx, async_rx) = mpsc::channel::<AsyncWorkDone>();
    let mut clients: HashMap<u64, ConnectedClient> = HashMap::new();
    let mut next_client_id: u64 = 1;
    let mut had_authenticated_client = false;
    let mut all_disconnected_since: Option<Instant> = None;
    let mut shutdown_requested = false;

    while !shutdown_requested && !parent_gone.load(Ordering::Relaxed) {
        // 1. Accept any incoming local IPC connections (capped per tick)
        for _ in 0..16 {
            match listener.accept() {
                Ok((stream, _)) => {
                    let client_id = next_client_id;
                    next_client_id = next_client_id.wrapping_add(1);
                    let (out_tx, out_rx) = mpsc::sync_channel::<String>(CLIENT_OUT_QUEUE_CAP);
                    if spawn_client_threads(client_id, stream, cmd_tx.clone(), out_rx) {
                        clients.insert(
                            client_id,
                            ConnectedClient {
                                tx: out_tx,
                                authenticated: false,
                            },
                        );
                        all_disconnected_since = None;
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        // 2. Process all queued IPC commands
        while let Ok(msg) = cmd_rx.try_recv() {
            match msg {
                ClientMessage::Disconnected { client_id } => {
                    clients.remove(&client_id);
                }
                ClientMessage::TooLong { client_id } => {
                    let err = IpcWireMessage::Response(Box::new(IpcResponse::failure(
                        0,
                        "Команда слишком длинная",
                    )));
                    send_to_client(&mut clients, client_id, &err);
                }
                ClientMessage::Inbound { client_id, line } => {
                    if line.len() > MAX_IPC_LINE_BYTES {
                        let err = IpcWireMessage::Response(Box::new(IpcResponse::failure(
                            0,
                            "Команда слишком длинная",
                        )));
                        send_to_client(&mut clients, client_id, &err);
                        continue;
                    }

                    let envelope: IpcEnvelope = match serde_json::from_str(&line) {
                        Ok(env) => env,
                        Err(e) => {
                            let err = IpcWireMessage::Response(Box::new(IpcResponse::failure(
                                0,
                                format!("Невалидный JSON: {e}"),
                            )));
                            send_to_client(&mut clients, client_id, &err);
                            continue;
                        }
                    };

                    if !constant_time_eq(envelope.token.as_bytes(), token.as_bytes()) {
                        let err = IpcWireMessage::Response(Box::new(IpcResponse::failure(
                            envelope.id,
                            "Неверный токен авторизации IPC",
                        )));
                        send_to_client(&mut clients, client_id, &err);
                        continue;
                    }

                    if let Some(client) = clients.get_mut(&client_id) {
                        client.authenticated = true;
                        had_authenticated_client = true;
                        all_disconnected_since = None;
                    }

                    match envelope.command {
                        IpcCommand::DownloadSharedSave => {
                            spawn_async_download(
                                async_tx.clone(),
                                client_id,
                                envelope.id,
                                manager.prepare_download_shared_save(),
                            );
                        }
                        IpcCommand::DownloadSharedBridge { kind } => {
                            spawn_async_download(
                                async_tx.clone(),
                                client_id,
                                envelope.id,
                                manager.prepare_download_shared_bridge(&kind),
                            );
                        }
                        IpcCommand::DownloadSharedWorkshopPack { workshop_id } => {
                            spawn_async_download(
                                async_tx.clone(),
                                client_id,
                                envelope.id,
                                manager.prepare_download_shared_workshop_pack(&workshop_id),
                            );
                        }
                        IpcCommand::SyncModsFromHost => {
                            let id = envelope.id;
                            match manager.prepare_sync_mods_from_host() {
                                Ok(prep) => {
                                    if prep.diff.missing_on_client.is_empty()
                                        && prep.diff.version_mismatch.is_empty()
                                    {
                                        let resp = IpcResponse::success(
                                            id,
                                            Some(IpcPayload::ModSyncResult {
                                                synced_files: Vec::new(),
                                                state: Box::new(manager.snapshot()),
                                            }),
                                        );
                                        send_to_client(
                                            &mut clients,
                                            client_id,
                                            &IpcWireMessage::Response(Box::new(resp)),
                                        );
                                    } else {
                                        let tx = async_tx.clone();
                                        std::thread::spawn(move || {
                                            let result = prep.execute();
                                            let _ = tx.send(AsyncWorkDone::CommitModSync {
                                                client_id,
                                                id,
                                                result,
                                            });
                                        });
                                    }
                                }
                                Err(e) => {
                                    let resp = IpcResponse::failure(id, e);
                                    send_to_client(
                                        &mut clients,
                                        client_id,
                                        &IpcWireMessage::Response(Box::new(resp)),
                                    );
                                }
                            }
                        }
                        IpcCommand::PublishSharedWorkshopPack {
                            app_id,
                            workshop_id,
                            title,
                            bundle_path,
                        } => {
                            let tx = async_tx.clone();
                            let id = envelope.id;
                            std::thread::spawn(move || {
                                let result =
                                    SessionManager::hash_validated_workshop_bundle(&bundle_path);
                                let _ = tx.send(AsyncWorkDone::CommitWorkshopPack {
                                    client_id,
                                    id,
                                    app_id,
                                    workshop_id,
                                    title,
                                    result,
                                });
                            });
                        }
                        other_cmd => {
                            let (resp, should_stop) =
                                handle_command(&mut manager, envelope.id, other_cmd);
                            let wire = IpcWireMessage::Response(Box::new(resp));
                            send_to_client(&mut clients, client_id, &wire);
                            if should_stop {
                                shutdown_requested = true;
                                break;
                            }
                        }
                    }
                }
            }
        }

        // 2b. Commit completed async file transfers/hashes without stalling heartbeats
        while let Ok(done) = async_rx.try_recv() {
            match done {
                AsyncWorkDone::SendResponse {
                    client_id,
                    response,
                } => {
                    let wire = IpcWireMessage::Response(response);
                    send_to_client(&mut clients, client_id, &wire);
                }
                AsyncWorkDone::CommitWorkshopPack {
                    client_id,
                    id,
                    app_id,
                    workshop_id,
                    title,
                    result,
                } => {
                    let response = match result.and_then(|(path, sha, size_bytes)| {
                        manager.commit_shared_workshop_pack(
                            &app_id,
                            &workshop_id,
                            &title,
                            path,
                            sha,
                            size_bytes,
                        )
                    }) {
                        Ok(()) => IpcResponse::success(
                            id,
                            Some(IpcPayload::State {
                                state: manager.snapshot(),
                            }),
                        ),
                        Err(e) => IpcResponse::failure(id, e),
                    };
                    let wire = IpcWireMessage::Response(Box::new(response));
                    send_to_client(&mut clients, client_id, &wire);
                }
                AsyncWorkDone::CommitModSync {
                    client_id,
                    id,
                    result,
                } => {
                    let response = match result.and_then(|(gid, gdir, manifest, synced)| {
                        manager
                            .finish_sync_mods_from_host(&gid, &gdir, &manifest)
                            .map(|()| synced)
                    }) {
                        Ok(synced_files) => IpcResponse::success(
                            id,
                            Some(IpcPayload::ModSyncResult {
                                synced_files,
                                state: Box::new(manager.snapshot()),
                            }),
                        ),
                        Err(e) => IpcResponse::failure(id, e),
                    };
                    let wire = IpcWireMessage::Response(Box::new(response));
                    send_to_client(&mut clients, client_id, &wire);
                }
            }
        }

        if watch_stdin && had_authenticated_client && clients.is_empty() {
            let since = *all_disconnected_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= NO_CLIENT_GRACE {
                break;
            }
        } else {
            all_disconnected_since = None;
        }

        // 3. Tick LAN discovery & session state machine
        let log_messages = manager.tick();
        for msg in log_messages {
            broadcast_event(
                &mut clients,
                &IpcEvent::Log {
                    level: "info".to_string(),
                    message: msg,
                },
            );
        }

        if manager.take_dirty() {
            let state = manager.snapshot();
            if let Some(ref mesh) = lan_mesh {
                let mut mesh_peers = Vec::new();
                let self_peer_id = manager.local_peer_id();
                for peer in &state.session.peers {
                    if peer.peer_id == self_peer_id {
                        continue;
                    }
                    if let Ok(sock) = peer.addr.parse::<std::net::SocketAddr>() {
                        if let Some(mp) = sock.port().checked_add(50) {
                            mesh_peers.push(std::net::SocketAddr::new(sock.ip(), mp));
                        }
                    }
                }
                mesh.update_remote_peers(mesh_peers);
            }
            broadcast_event(
                &mut clients,
                &IpcEvent::StateChanged {
                    state: Box::new(state),
                },
            );
        }

        std::thread::sleep(Duration::from_millis(25));
    }

    if let Some(mut mesh) = lan_mesh.take() {
        mesh.stop();
    }
    manager.close_room();
    Ok(())
}

fn handle_command(
    manager: &mut SessionManager,
    id: u64,
    command: IpcCommand,
) -> (IpcResponse, bool) {
    match command {
        IpcCommand::Ping => (
            IpcResponse::success(
                id,
                Some(IpcPayload::Pong {
                    version: PROTOCOL_VERSION,
                }),
            ),
            false,
        ),
        IpcCommand::GetState => (
            IpcResponse::success(
                id,
                Some(IpcPayload::State {
                    state: manager.snapshot(),
                }),
            ),
            false,
        ),
        IpcCommand::InspectGame { game_dir } => match manager.inspect_game(&game_dir) {
            Ok(inspection) => (
                IpcResponse::success(id, Some(IpcPayload::Inspection { inspection })),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::AddGame { game_dir } => match manager.add_game(&game_dir) {
            Ok(game) => (
                IpcResponse::success(id, Some(IpcPayload::GameAdded { game })),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::ScanDirectory {
            root_dir,
            max_depth,
        } => match manager.scan_directory(&root_dir, max_depth) {
            Ok(added_count) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::ScanResult {
                        added_count,
                        state: Box::new(manager.snapshot()),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::AutoDiscoverStoreGames => match manager.auto_discover_store_games() {
            Ok(added_count) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::ScanResult {
                        added_count,
                        state: Box::new(manager.snapshot()),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::ImportMod { game_id, file_path } => {
            match manager.import_mod(&game_id, &file_path) {
                Ok(game) => (
                    IpcResponse::success(id, Some(IpcPayload::GameAdded { game })),
                    false,
                ),
                Err(e) => (IpcResponse::failure(id, e), false),
            }
        }
        IpcCommand::SyncModsFromHost => match manager.sync_mods_from_host() {
            Ok(synced_files) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::ModSyncResult {
                        synced_files,
                        state: Box::new(manager.snapshot()),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::GetModLibraryDir { game_id } => match manager.get_mod_library_dir(&game_id) {
            Ok(path) => (
                IpcResponse::success(id, Some(IpcPayload::PathValue { path })),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::RemoveGame { game_id } => match manager.remove_game(&game_id) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::SetProfile {
            player_name,
            bind_ip,
            broadcast_addrs,
            local_loopback_discovery,
        } => match manager.set_profile(
            player_name,
            bind_ip,
            broadcast_addrs,
            local_loopback_discovery,
        ) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::HostRoom {
            game_id,
            room_name,
            max_players,
            session_port,
        } => match manager.host_room(&game_id, room_name, max_players, session_port) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::CloseRoom => {
            manager.close_room();
            (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            )
        }
        IpcCommand::JoinRoom {
            host_ip,
            session_port,
            game_id,
        } => match manager.join_room(&host_ip, session_port, &game_id) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::LeaveRoom => {
            manager.leave_room();
            (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            )
        }
        IpcCommand::PublishSharedSave {
            bundle_path,
            created_at_display,
        } => match manager.publish_shared_save(&bundle_path, &created_at_display) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::DownloadSharedSave => match manager.download_shared_save() {
            Ok(path) => (
                IpcResponse::success(id, Some(IpcPayload::PathValue { path })),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::PublishSharedBridge {
            kind,
            bundle_path,
            variant,
        } => match manager.publish_shared_bridge(&kind, &bundle_path, &variant) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::DownloadSharedBridge { kind } => match manager.download_shared_bridge(&kind) {
            Ok(path) => (
                IpcResponse::success(id, Some(IpcPayload::PathValue { path })),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::PublishSharedWorkshopPack {
            app_id,
            workshop_id,
            title,
            bundle_path,
        } => {
            match manager.publish_shared_workshop_pack(&app_id, &workshop_id, &title, &bundle_path)
            {
                Ok(()) => (
                    IpcResponse::success(
                        id,
                        Some(IpcPayload::State {
                            state: manager.snapshot(),
                        }),
                    ),
                    false,
                ),
                Err(e) => (IpcResponse::failure(id, e), false),
            }
        }
        IpcCommand::DownloadSharedWorkshopPack { workshop_id } => {
            match manager.download_shared_workshop_pack(&workshop_id) {
                Ok(path) => (
                    IpcResponse::success(id, Some(IpcPayload::PathValue { path })),
                    false,
                ),
                Err(e) => (IpcResponse::failure(id, e), false),
            }
        }
        IpcCommand::SetModSyncEndpoint { endpoint } => {
            match manager.set_mod_sync_endpoint(endpoint.as_deref()) {
                Ok(()) => (
                    IpcResponse::success(
                        id,
                        Some(IpcPayload::State {
                            state: manager.snapshot(),
                        }),
                    ),
                    false,
                ),
                Err(e) => (IpcResponse::failure(id, e), false),
            }
        }
        IpcCommand::SetGameLobbyId { lobby_id } => {
            match manager.set_game_lobby_id(lobby_id.as_deref()) {
                Ok(()) => (
                    IpcResponse::success(
                        id,
                        Some(IpcPayload::State {
                            state: manager.snapshot(),
                        }),
                    ),
                    false,
                ),
                Err(e) => (IpcResponse::failure(id, e), false),
            }
        }
        IpcCommand::SendChatMessage { text, kind } => {
            match manager.send_chat_message(&text, &kind) {
                Ok(()) => (
                    IpcResponse::success(
                        id,
                        Some(IpcPayload::State {
                            state: manager.snapshot(),
                        }),
                    ),
                    false,
                ),
                Err(e) => (IpcResponse::failure(id, e), false),
            }
        }
        IpcCommand::SetPeerPreflight { preflight } => match manager.set_peer_preflight(preflight) {
            Ok(()) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::TriggerSyncStart => match manager.trigger_sync_start() {
            Ok(_) => (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            ),
            Err(e) => (IpcResponse::failure(id, e), false),
        },
        IpcCommand::RefreshDiscovery => {
            manager.refresh_discovery();
            (
                IpcResponse::success(
                    id,
                    Some(IpcPayload::State {
                        state: manager.snapshot(),
                    }),
                ),
                false,
            )
        }
        IpcCommand::Shutdown => (IpcResponse::success(id, None), true),
    }
}

fn send_to_client(
    clients: &mut HashMap<u64, ConnectedClient>,
    client_id: u64,
    wire: &IpcWireMessage,
) {
    let Ok(line) = serde_json::to_string(wire) else {
        return;
    };
    let should_remove = if let Some(client) = clients.get(&client_id) {
        client.tx.send(line).is_err()
    } else {
        false
    };
    if should_remove {
        clients.remove(&client_id);
    }
}

fn broadcast_event(clients: &mut HashMap<u64, ConnectedClient>, event: &IpcEvent) {
    let wire = IpcWireMessage::Event(event.clone());
    let Ok(line) = serde_json::to_string(&wire) else {
        return;
    };
    clients.retain(|_, c| {
        if !c.authenticated {
            return true;
        }
        match c.tx.try_send(line.clone()) {
            Ok(()) | Err(TrySendError::Full(_)) => true,
            Err(TrySendError::Disconnected(_)) => false,
        }
    });
}

fn spawn_client_threads(
    client_id: u64,
    stream: TcpStream,
    cmd_tx: Sender<ClientMessage>,
    out_rx: Receiver<String>,
) -> bool {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let Ok(write_stream) = stream.try_clone() else {
        return false;
    };

    std::thread::spawn(move || {
        let mut writer = write_stream;
        while let Ok(line) = out_rx.recv() {
            if writeln!(writer, "{line}").is_err() || writer.flush().is_err() {
                break;
            }
        }
        let _ = writer.shutdown(Shutdown::Both);
    });

    std::thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            let read_res = (&mut reader)
                .take((MAX_IPC_LINE_BYTES + 1) as u64)
                .read_line(&mut line);
            match read_res {
                Ok(0) => break,
                Ok(n) => {
                    if n > MAX_IPC_LINE_BYTES && !line.ends_with('\n') {
                        // Drain remaining bytes of oversized line until newline or EOF before reporting
                        let mut discard = [0u8; 4096];
                        let mut hit_newline = false;
                        loop {
                            match reader.read(&mut discard) {
                                Ok(0) | Err(_) => break,
                                Ok(m) => {
                                    if discard[..m].contains(&b'\n') {
                                        hit_newline = true;
                                        break;
                                    }
                                }
                            }
                        }
                        if cmd_tx.send(ClientMessage::TooLong { client_id }).is_err()
                            || !hit_newline
                        {
                            break;
                        }
                        continue;
                    }
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if cmd_tx
                        .send(ClientMessage::Inbound {
                            client_id,
                            line: trimmed.to_string(),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = cmd_tx.send(ClientMessage::Disconnected { client_id });
    });

    true
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unauthenticated_clients_do_not_receive_broadcast_events() {
        let (unauth_tx, unauth_rx) = mpsc::sync_channel(8);
        let (auth_tx, auth_rx) = mpsc::sync_channel(8);
        let mut clients = HashMap::new();
        clients.insert(
            1,
            ConnectedClient {
                tx: unauth_tx,
                authenticated: false,
            },
        );
        clients.insert(
            2,
            ConnectedClient {
                tx: auth_tx,
                authenticated: true,
            },
        );

        broadcast_event(
            &mut clients,
            &IpcEvent::Log {
                level: "info".to_string(),
                message: "secret".to_string(),
            },
        );

        assert!(unauth_rx.try_recv().is_err());
        assert!(auth_rx.try_recv().is_ok());
    }
}
