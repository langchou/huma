-- Huma v2 Enterprise Self-Hosted Sync Catalog Server — SQLite Schema (v1)
-- Single-binary small-team zero-ops mode (WAL + IMMEDIATE transactions + FTS5 trigram)

-- 0. Schema migrations
CREATE TABLE IF NOT EXISTS server_schema_migrations (
    version      INTEGER PRIMARY KEY,
    applied_at   TEXT NOT NULL
);

-- 1. Strictly monotonic gapless sequence counters (global sync seq & audit seq)
CREATE TABLE IF NOT EXISTS server_sequences (
    scope_key    TEXT PRIMARY KEY,
    last_seq     INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO server_sequences(scope_key, last_seq) VALUES ('sync_seq', 0);
INSERT OR IGNORE INTO server_sequences(scope_key, last_seq) VALUES ('audit_seq', 0);

-- 2. Bearer tokens / API keys (SHA-256 hashed at rest; never stores plaintext tokens)
CREATE TABLE IF NOT EXISTS server_tokens (
    token_hash   TEXT PRIMARY KEY,
    actor_id     TEXT NOT NULL,
    org_id       TEXT NOT NULL,
    roles_json   TEXT NOT NULL DEFAULT '[]',
    revoked      INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT NOT NULL,
    revoked_at   TEXT
);
CREATE INDEX IF NOT EXISTS idx_server_tokens_org_actor
    ON server_tokens(org_id, actor_id);

-- 3. Per-project RBAC grants
CREATE TABLE IF NOT EXISTS server_rbac_grants (
    org_id       TEXT NOT NULL,
    actor_id     TEXT NOT NULL,
    project_id   TEXT NOT NULL,         -- specific project_id or '*' for org-wide
    role         TEXT NOT NULL CHECK (role IN ('org_admin', 'project_writer', 'project_reader', 'auditor')),
    revoked      INTEGER NOT NULL DEFAULT 0,
    granted_by   TEXT NOT NULL,
    created_at   TEXT NOT NULL,
    revoked_at   TEXT,
    PRIMARY KEY (org_id, actor_id, project_id, role)
);
CREATE INDEX IF NOT EXISTS idx_server_rbac_grants_actor
    ON server_rbac_grants(org_id, actor_id, revoked);

-- 4. Multi-tenant projects (tracks encryption tier for Zero-Knowledge E2EE vs Enterprise KMS)
CREATE TABLE IF NOT EXISTS server_projects (
    org_id           TEXT NOT NULL,
    project_id       TEXT NOT NULL,
    name             TEXT NOT NULL,
    name_hlc         TEXT NOT NULL,
    project_kind     TEXT NOT NULL DEFAULT 'git',
    git_root_commit  TEXT,
    git_remote_url   TEXT,
    harnesses_json   TEXT NOT NULL DEFAULT '[]',
    enc_tier         TEXT NOT NULL DEFAULT 'enterprise_kms'
                     CHECK (enc_tier IN ('e2ee_passphrase', 'e2ee_x25519', 'enterprise_kms')),
    created_at       TEXT NOT NULL,
    updated_hlc      TEXT NOT NULL,
    PRIMARY KEY (org_id, project_id)
);
CREATE INDEX IF NOT EXISTS idx_server_projects_org_updated
    ON server_projects(org_id, updated_hlc DESC);

-- 5. Multi-tenant logical sessions (UUIDv7)
CREATE TABLE IF NOT EXISTS server_sessions (
    org_id                  TEXT NOT NULL,
    project_id              TEXT NOT NULL,
    session_id              TEXT NOT NULL,
    display_slug            TEXT NOT NULL,
    title                   TEXT NOT NULL,
    title_hlc               TEXT NOT NULL,
    origin_harness          TEXT NOT NULL,
    origin_conversation_id  TEXT,
    origin_device_id        TEXT NOT NULL,
    visibility              TEXT NOT NULL DEFAULT 'project',
    archived                INTEGER NOT NULL DEFAULT 0,
    created_at              TEXT NOT NULL,
    updated_hlc             TEXT NOT NULL,
    PRIMARY KEY (org_id, project_id, session_id)
);
CREATE INDEX IF NOT EXISTS idx_server_sessions_org_session
    ON server_sessions(org_id, session_id);
CREATE INDEX IF NOT EXISTS idx_server_sessions_project_updated
    ON server_sessions(org_id, project_id, updated_hlc DESC);

-- 6. Multi-head pointers keyed by (org_id, project_id, session_id, head_id)
CREATE TABLE IF NOT EXISTS server_session_heads (
    org_id                  TEXT NOT NULL,
    project_id              TEXT NOT NULL,
    session_id              TEXT NOT NULL,
    head_id                 TEXT NOT NULL,
    owner_device_id         TEXT NOT NULL,
    owner_actor_id          TEXT,
    harness                 TEXT NOT NULL,
    source_conversation_id  TEXT,
    head_snapshot_hash      TEXT NOT NULL,
    tip_turn_hash           TEXT,
    pack_hash               TEXT NOT NULL,
    required_chunks_json    TEXT NOT NULL DEFAULT '[]',
    forked_from_json        TEXT,
    server_seq              INTEGER NOT NULL,
    updated_hlc             TEXT NOT NULL,
    updated_at              TEXT NOT NULL,
    PRIMARY KEY (org_id, project_id, session_id, head_id)
);
CREATE INDEX IF NOT EXISTS idx_server_heads_org_proj_seq
    ON server_session_heads(org_id, project_id, server_seq DESC);

-- 7. Session OR-Set tags
CREATE TABLE IF NOT EXISTS server_session_tags (
    org_id        TEXT NOT NULL,
    project_id    TEXT NOT NULL,
    session_id    TEXT NOT NULL,
    tag           TEXT NOT NULL,
    added_hlc     TEXT NOT NULL,
    deleted_hlc   TEXT,
    PRIMARY KEY (org_id, session_id, tag)
);

-- 8. Monotonic sync event log for incremental PullBatch streaming
CREATE TABLE IF NOT EXISTS server_events (
    server_seq        INTEGER NOT NULL,
    event_ordinal     INTEGER NOT NULL,
    event_id          TEXT NOT NULL UNIQUE,
    org_id            TEXT NOT NULL,
    project_id        TEXT NOT NULL,
    session_id        TEXT,
    head_id           TEXT,
    writer_device_id  TEXT NOT NULL,
    actor_id          TEXT NOT NULL,
    event_type        TEXT NOT NULL,
    hlc               TEXT NOT NULL,
    event_json        TEXT NOT NULL,
    created_at        TEXT NOT NULL,
    PRIMARY KEY (server_seq, event_ordinal)
);
CREATE INDEX IF NOT EXISTS idx_server_events_org_proj_seq
    ON server_events(org_id, project_id, server_seq ASC, event_ordinal ASC);
CREATE INDEX IF NOT EXISTS idx_server_events_org_seq
    ON server_events(org_id, server_seq ASC, event_ordinal ASC);

-- 9. Org-scoped object presence registry for enterprise instant dedup on presign
CREATE TABLE IF NOT EXISTS server_objects (
    org_id            TEXT NOT NULL,
    object_kind       TEXT NOT NULL CHECK (object_kind IN ('pack', 'chunk')),
    object_hash       TEXT NOT NULL,
    object_key        TEXT NOT NULL,
    size_bytes        INTEGER NOT NULL DEFAULT 0,
    first_project_id  TEXT NOT NULL,
    uploaded_by_actor TEXT NOT NULL,
    created_at        TEXT NOT NULL,
    PRIMARY KEY (org_id, object_kind, object_hash)
);

-- 9b. Per-project object membership registry (enforces project-scoped presign GET & eliminates cross-project existence oracle)
CREATE TABLE IF NOT EXISTS server_project_objects (
    org_id      TEXT NOT NULL,
    project_id  TEXT NOT NULL,
    kind        TEXT NOT NULL CHECK (kind IN ('pack', 'chunk')),
    hash        TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    PRIMARY KEY (org_id, project_id, kind, hash)
);
CREATE INDEX IF NOT EXISTS idx_server_project_objects_org_kh
    ON server_project_objects(org_id, kind, hash);

-- 10. Enterprise KMS indexed turns & PR<->Session provenance (NEVER populated for E2EE projects!)
CREATE TABLE IF NOT EXISTS server_turns (
    org_id           TEXT NOT NULL,
    project_id       TEXT NOT NULL,
    session_id       TEXT NOT NULL,
    head_id          TEXT NOT NULL,
    turn_hash        TEXT NOT NULL,
    role             TEXT NOT NULL,
    source_harness   TEXT NOT NULL,
    content_text     TEXT NOT NULL,
    code_commit_sha  TEXT,
    code_branch      TEXT,
    pr_url           TEXT,
    created_at       TEXT NOT NULL,
    hlc              TEXT NOT NULL,
    PRIMARY KEY (org_id, project_id, turn_hash)
);
CREATE INDEX IF NOT EXISTS idx_server_turns_org_proj_session
    ON server_turns(org_id, project_id, session_id, head_id, hlc ASC);

-- 11. Enterprise KMS KEKs, wrapped DEK versions, and principal revocations
CREATE TABLE IF NOT EXISTS server_kms_keks (
    org_id            TEXT NOT NULL,
    kek_ref           TEXT NOT NULL,
    kek_material_b64  TEXT NOT NULL,
    status            TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'revoked', 'shredded')),
    created_at        TEXT NOT NULL,
    revoked_at        TEXT,
    PRIMARY KEY (org_id, kek_ref)
);

CREATE TABLE IF NOT EXISTS server_vault_keys (
    org_id           TEXT NOT NULL,
    key_id           TEXT NOT NULL,
    scope_type       TEXT NOT NULL CHECK (scope_type IN ('vault', 'project', 'session')),
    scope_id         TEXT NOT NULL,
    enc_tier         TEXT NOT NULL CHECK (enc_tier IN ('e2ee_passphrase', 'e2ee_x25519', 'enterprise_kms')),
    wrapped_dek_b64  TEXT NOT NULL,
    kek_ref          TEXT NOT NULL,
    status           TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'rotated', 'revoked')),
    created_at       TEXT NOT NULL,
    revoked_at       TEXT,
    PRIMARY KEY (org_id, key_id)
);
CREATE INDEX IF NOT EXISTS idx_server_vault_keys_scope
    ON server_vault_keys(org_id, scope_type, scope_id, status);

-- Zero-Knowledge E2EE wrapped vault key registry keyed by (org_id, scope_key).
-- Stores ONLY VaultKeyMeta JSON (Argon2id salt + AES-GCM wrapped DEK); NEVER the passphrase!
CREATE TABLE IF NOT EXISTS server_e2ee_vault_keys (
    org_id          TEXT NOT NULL,
    scope_key       TEXT NOT NULL,
    vault_key_json  TEXT NOT NULL,
    created_by      TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    PRIMARY KEY (org_id, scope_key)
);

CREATE TABLE IF NOT EXISTS server_kms_principal_revocations (
    org_id      TEXT NOT NULL,
    actor_id    TEXT NOT NULL,
    kek_ref     TEXT NOT NULL,        -- '*' for all KEKs in org, or specific kek_ref
    revoked_by  TEXT NOT NULL,
    reason      TEXT,
    revoked_at  TEXT NOT NULL,
    PRIMARY KEY (org_id, actor_id, kek_ref)
);

-- 12. Verifiable per-org SHA-256 hash-chained immutable audit log
CREATE TABLE IF NOT EXISTS server_audit_log (
    org_id         TEXT NOT NULL,
    seq            INTEGER NOT NULL,
    actor_id       TEXT NOT NULL,
    action         TEXT NOT NULL,
    resource_type  TEXT NOT NULL,
    resource_id    TEXT NOT NULL,
    outcome        TEXT NOT NULL CHECK (outcome IN ('allow', 'deny')),
    details_json   TEXT NOT NULL,
    created_at     TEXT NOT NULL,
    prev_hash      TEXT NOT NULL,
    entry_hash     TEXT NOT NULL,
    PRIMARY KEY (org_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_server_audit_org_seq
    ON server_audit_log(org_id, seq ASC);

-- 13. FTS5 trigram global search (ONLY populated for Enterprise KMS projects!)
CREATE VIRTUAL TABLE IF NOT EXISTS server_fts_sessions USING fts5(
    org_id UNINDEXED,
    project_id UNINDEXED,
    session_id UNINDEXED,
    title,
    display_slug,
    tokenize = 'trigram'
);

CREATE VIRTUAL TABLE IF NOT EXISTS server_fts_turns USING fts5(
    org_id UNINDEXED,
    project_id UNINDEXED,
    session_id UNINDEXED,
    turn_hash UNINDEXED,
    content_text,
    tokenize = 'trigram'
);
