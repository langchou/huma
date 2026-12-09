//! Embedded Tailscale Peer-to-Peer Sync protocol, zero-duplication delta exporter,
//! loopback peer HTTP server, and authenticated Tailnet client.

pub mod client;
pub mod export;
pub mod protocol;
pub mod server;

pub use client::{PeerSyncOptions, TailscalePeerClient, TailscalePeerEndpoint};
pub use export::export_peer_delta;
pub use protocol::{
    decode_cas_batch_frames, encode_cas_batch_frames, tailscale_peer_remote_name, CasBatchItem,
    CasBatchRequest, CasItemKind, PeerDeltaResponse, PeerHelloResponse, PeerNudgeRequest,
    PeerNudgeResponse, PeerSyncProgress, PeerSyncProgressCallback, PeerSyncReport,
    VerifiedPeerContext, CAS_BATCH_MAGIC, DEFAULT_TAILSCALE_MESH_PORT, INTERNAL_TOKEN_HEADER,
    PEER_PROTOCOL_VERSION, VERIFIED_HOST_HEADER, VERIFIED_IP_HEADER, VERIFIED_LOGIN_HEADER,
    VERIFIED_NODE_ID_HEADER,
};
pub use server::{
    spawn_peer_sync_server, PeerNudgeCallback, PeerSyncServerConfig, PeerSyncServerHandle,
    PeerVaultProvider, PeerVaultSnapshot,
};
