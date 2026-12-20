#![forbid(unsafe_code)]

pub mod hub;
pub mod p2p;
pub mod protocol;

pub use hub::{LanMeshClient, LanMeshServer};
pub use p2p::{MeshFrame, P2PMultiplexer};
pub use protocol::{
    MeshLobby, MeshPeer, P2PReliability, ShimMessage, ShimRequest, SHIM_IPC_VERSION,
};
