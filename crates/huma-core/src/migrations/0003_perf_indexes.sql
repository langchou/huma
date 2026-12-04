-- Migration 0003: Performance covering indexes & turns.content_bytes denormalization
-- Applied idempotently by V2Database::run_migrations via PRAGMA table_info checks
-- so re-opening already-migrated databases never fails with duplicate column errors.
ALTER TABLE turns ADD COLUMN content_bytes INTEGER NOT NULL DEFAULT 0;

UPDATE turns
SET content_bytes = COALESCE(
    LENGTH(CAST(content_text AS BLOB)),
    LENGTH(CAST(content_preview AS BLOB)),
    0
)
WHERE content_bytes = 0;

CREATE INDEX IF NOT EXISTS idx_turns_created_session_bytes
    ON turns(created_at, session_id, content_bytes);

CREATE INDEX IF NOT EXISTS idx_turns_pack_hash
    ON turns(pack_hash)
    WHERE pack_hash IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_snapshots_pack_hash
    ON snapshots(pack_hash)
    WHERE pack_hash IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_outbox_event_type_hlc
    ON outbox_events(event_type, hlc ASC);

CREATE INDEX IF NOT EXISTS idx_sessions_origin_harness
    ON sessions(origin_harness, session_id);

CREATE INDEX IF NOT EXISTS idx_turns_session_synthesize
    ON turns(session_id, hlc ASC, seq_hint ASC)
    WHERE turn_type = 'synthesize';
