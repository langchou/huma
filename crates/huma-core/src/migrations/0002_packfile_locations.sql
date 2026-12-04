-- Migration 0002: Packfile (HPAK1) location columns on remote_objects
-- Applied idempotently by V2Database::run_migrations via PRAGMA table_info checks
-- so re-opening already-migrated v2.0.x databases never fails with duplicate column errors.
ALTER TABLE remote_objects ADD COLUMN packfile_key TEXT;
ALTER TABLE remote_objects ADD COLUMN pack_offset INTEGER;
ALTER TABLE remote_objects ADD COLUMN pack_length INTEGER;
ALTER TABLE remote_objects ADD COLUMN pack_class TEXT;
CREATE INDEX IF NOT EXISTS idx_remote_objects_packfile
    ON remote_objects(remote_name, packfile_key)
    WHERE packfile_key IS NOT NULL;
