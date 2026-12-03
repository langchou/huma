//! Mode A Zero-Server High-Concurrency Per-Writer Partitioned WAL & Sync Engine
//! (`ARCHITECTURE_V2.md` §5.2, ADR-6, ADR-7).

pub mod catalog;
pub mod codec;
pub mod engine;
pub mod layout;

pub use catalog::{ModeACatalog, ModeACatalogOptions, PulledEventWithWriter};
pub use codec::VaultEncryptionConfig;
pub use engine::{
    BidirectionalSyncReport, HydrateHeadReport, HydrationMode, ModeASyncEngine, PullReport,
    PushOptions, PushReport,
};
pub use layout::{
    chunk_key, epoch_filename, epoch_key, pack_key, parse_chunk_key, parse_epoch_key,
    parse_pack_key, parse_wal_segment_key, parse_writer_cursor_key, validate_writer_device_id,
    wal_segment_filename, wal_segment_key, writer_cursor_key, writer_wal_prefix, EpochDocument,
    ParsedEpochKey, ParsedWalKey, VaultManifest, WriterCursor, CHUNKS_PREFIX, EPOCHS_PREFIX,
    HEPOCH_FORMAT_V1, PACKS_PREFIX, VAULT_MANIFEST_KEY, VAULT_PROTOCOL_VERSION, WRITERS_PREFIX,
};
