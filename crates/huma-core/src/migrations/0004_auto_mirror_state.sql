-- Migration 0004: Per-Agent Auto-Mirroring state & echo-loop prevention
-- Tracks Huma-owned native mirrors written to local agent storage so subsequent
-- scans skip unmodified echoes and detect when source snapshots advance.
CREATE TABLE IF NOT EXISTS auto_mirror_records (
    target_harness          TEXT NOT NULL,
    source_session_id       TEXT NOT NULL,
    source_head_id          TEXT NOT NULL,
    source_snapshot_hash    TEXT NOT NULL,
    target_conversation_id  TEXT NOT NULL,
    target_file_mtime_ms    INTEGER,
    target_turn_count       INTEGER NOT NULL DEFAULT 0,
    mirrored_at             TEXT NOT NULL,
    PRIMARY KEY (target_harness, source_session_id, source_head_id)
);

CREATE INDEX IF NOT EXISTS idx_auto_mirror_target_conv
    ON auto_mirror_records(target_harness, target_conversation_id);

CREATE INDEX IF NOT EXISTS idx_auto_mirror_session
    ON auto_mirror_records(source_session_id);

CREATE INDEX IF NOT EXISTS idx_auto_mirror_target_head
    ON auto_mirror_records(target_harness, source_head_id);

CREATE INDEX IF NOT EXISTS idx_local_head_bindings_harness_session
    ON local_head_bindings(harness, session_id, head_id);
