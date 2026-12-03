-- 0. Schema 版本追踪
CREATE TABLE IF NOT EXISTS schema_migrations (
    version      INTEGER PRIMARY KEY,
    applied_at   TEXT NOT NULL
);

-- 1. 项目空间表
CREATE TABLE IF NOT EXISTS projects (
    project_id       TEXT PRIMARY KEY,              -- git-<hex> / dir-<hex> / _global
    org_id           TEXT NOT NULL DEFAULT 'local',
    name             TEXT NOT NULL,
    name_hlc         TEXT NOT NULL,                 -- LWW-HLC
    kind             TEXT NOT NULL CHECK (kind IN ('git', 'directory', 'global')),
    git_root_commit  TEXT,
    git_remote_url   TEXT,
    harnesses_json   TEXT NOT NULL DEFAULT '[]',    -- OR-Set 并集（按字母序归一化）
    created_at       TEXT NOT NULL,
    updated_hlc      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_projects_org_updated ON projects(org_id, updated_hlc DESC);

-- 2. 逻辑会话根表（一个任务一棵树，主键为 UUIDv7）
CREATE TABLE IF NOT EXISTS sessions (
    session_id              TEXT PRIMARY KEY,       -- UUIDv7
    org_id                  TEXT NOT NULL DEFAULT 'local',
    project_id              TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    display_slug            TEXT NOT NULL,          -- 仅用于人类可读展示，非唯一主键
    title                   TEXT NOT NULL,
    title_hlc               TEXT NOT NULL,          -- LWW-HLC
    origin_harness          TEXT NOT NULL,          -- 首次创建该会话的 Harness
    origin_conversation_id  TEXT,                   -- 初始原生会话 ID
    origin_device_id        TEXT NOT NULL,
    visibility              TEXT NOT NULL DEFAULT 'private'
                            CHECK (visibility IN ('private', 'project', 'org')),
    visibility_hlc          TEXT NOT NULL,
    archived                INTEGER NOT NULL DEFAULT 0,
    archived_hlc            TEXT NOT NULL,
    created_at              TEXT NOT NULL,
    updated_hlc             TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sessions_project_updated
    ON sessions(project_id, updated_hlc DESC);
CREATE INDEX IF NOT EXISTS idx_sessions_updated
    ON sessions(updated_hlc DESC);
CREATE INDEX IF NOT EXISTS idx_sessions_origin_conv
    ON sessions(project_id, origin_harness, origin_conversation_id)
    WHERE origin_conversation_id IS NOT NULL;

-- 3. 多 Head 指针表（支持跨设备分叉 + 跨 Agent 接力）
CREATE TABLE IF NOT EXISTS session_heads (
    session_id               TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    head_id                  TEXT NOT NULL,         -- <deviceId>:<harness>:<branch>
    owner_device_id          TEXT NOT NULL,
    owner_actor_id           TEXT,                  -- 企业用户 ID（个人模式为 NULL）
    harness                  TEXT NOT NULL,         -- 本 Head 对应的 Harness（可与 origin_harness 不同！）
    source_conversation_id   TEXT,                  -- 本 Head 在该设备/Harness 下的原生 ID
    head_snapshot_hash       TEXT,                  -- 指向 snapshots.snapshot_hash
    tip_turn_hash            TEXT,                  -- 指向 turns.turn_hash
    forked_from_head_id      TEXT,                  -- 分叉来源 Head（根 Head 为 NULL）
    forked_from_turn_hash    TEXT,                  -- 分叉点 Turn 哈希
    fork_reason              TEXT CHECK (
                                 fork_reason IS NULL OR fork_reason IN (
                                     'concurrent-continuation',
                                     'cross-harness-handoff',
                                     'manual-fork',
                                     'synthesize',
                                     'v1-migration'
                                 )
                             ),
    status                   TEXT NOT NULL DEFAULT 'active'
                             CHECK (status IN ('active', 'archived', 'synthesized')),
    turn_count               INTEGER NOT NULL DEFAULT 0,
    artifact_count           INTEGER NOT NULL DEFAULT 0,
    has_native_mirror        INTEGER NOT NULL DEFAULT 0,
    native_mirror_hydrated   INTEGER NOT NULL DEFAULT 0, -- 懒加载状态：1=本地已有全部 chunks
    native_mirror_redacted   INTEGER NOT NULL DEFAULT 0, -- 1=因 DLP 策略剥离了原生二进制镜像
    last_turn_at             TEXT,
    updated_hlc              TEXT NOT NULL,
    PRIMARY KEY (session_id, head_id)
);
CREATE INDEX IF NOT EXISTS idx_heads_device_harness_conv
    ON session_heads(owner_device_id, harness, source_conversation_id)
    WHERE source_conversation_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_heads_updated
    ON session_heads(updated_hlc DESC);

-- 4. 本机绑定路由表（仅本地使用、不入云：确保 Device Affinity 与跨 Agent checkout 续写路由）
CREATE TABLE IF NOT EXISTS local_head_bindings (
    harness                 TEXT NOT NULL,
    source_conversation_id  TEXT NOT NULL,
    session_id              TEXT NOT NULL,
    head_id                 TEXT NOT NULL,
    bound_project_id        TEXT NOT NULL,
    last_ingested_mtime_ms  INTEGER,                -- 快速跳过未改动会话的保守水位
    last_ingested_turn_cnt  INTEGER NOT NULL DEFAULT 0,
    bound_at                TEXT NOT NULL,
    PRIMARY KEY (harness, source_conversation_id),
    FOREIGN KEY (session_id, head_id)
        REFERENCES session_heads(session_id, head_id) ON DELETE CASCADE
);

-- 5. 不可变 Turn 索引表（正文可内联缓存或指向本地 Pack）
CREATE TABLE IF NOT EXISTS turns (
    turn_hash         TEXT PRIMARY KEY,             -- SHA-256
    session_id        TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    seq_hint          INTEGER NOT NULL,             -- 展示辅助序号（因果关系以 turn_parents 为准）
    step_index        INTEGER,                      -- 原生 Harness 步号（用于增量去重）
    role              TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'system', 'tool')),
    turn_type         TEXT NOT NULL CHECK (
                          turn_type IN ('message', 'tool_call', 'tool_result', 'checkpoint', 'synthesize', 'system_event')
                      ),
    source_harness    TEXT NOT NULL,
    source_device     TEXT NOT NULL,
    model             TEXT,
    status            TEXT NOT NULL DEFAULT 'completed',
    code_commit_sha   TEXT,
    code_branch       TEXT,
    pr_url            TEXT,
    input_tokens      INTEGER,
    output_tokens     INTEGER,
    cache_read_tokens INTEGER,
    content_preview   TEXT NOT NULL,                -- 前 512 字符用于列表/搜索摘要
    content_text      TEXT,                         -- 完整脱敏文本（支持 FTS5 与离线浏览）
    pack_hash         TEXT,                         -- 所属不可变 .hpack 哈希（NULL 表示尚未打包出栈）
    dlp_redactions    INTEGER NOT NULL DEFAULT 0,   -- 本轮命中的 DLP 脱敏次数
    created_at        TEXT NOT NULL,
    hlc               TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_turns_session_hlc ON turns(session_id, hlc ASC);
CREATE INDEX IF NOT EXISTS idx_turns_session_step ON turns(session_id, source_harness, step_index)
    WHERE step_index IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_turns_code_commit ON turns(code_commit_sha)
    WHERE code_commit_sha IS NOT NULL;

-- 6. Turn 因果 DAG 边表（支持单父链、分叉与多父 Synthesize）
CREATE TABLE IF NOT EXISTS turn_parents (
    turn_hash         TEXT NOT NULL REFERENCES turns(turn_hash) ON DELETE CASCADE,
    parent_turn_hash  TEXT NOT NULL,                -- 允许乱序同步先存哈希，待父包落盘自动连通
    ordinal           INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (turn_hash, parent_turn_hash)
);
CREATE INDEX IF NOT EXISTS idx_turn_parents_parent ON turn_parents(parent_turn_hash);

-- 7. 不可变 Snapshot 表
CREATE TABLE IF NOT EXISTS snapshots (
    snapshot_hash          TEXT PRIMARY KEY,        -- SHA-256
    session_id             TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    head_id                TEXT NOT NULL,
    parent_snapshot_hash   TEXT,
    tip_turn_hash          TEXT,
    snapshot_kind          TEXT NOT NULL CHECK (
                               snapshot_kind IN ('auto', 'checkpoint', 'fork', 'head_latest', 'synthesize')
                           ),
    checkpoint_name        TEXT,                    -- 仅 checkpoint 类型非空
    context_blob_sha256    TEXT,                    -- context.md 原始 SHA-256
    pack_hash              TEXT,
    created_at             TEXT NOT NULL,
    hlc                    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_snapshots_session_head ON snapshots(session_id, head_id, hlc DESC);
CREATE INDEX IF NOT EXISTS idx_snapshots_checkpoint ON snapshots(checkpoint_name)
    WHERE checkpoint_name IS NOT NULL;

-- 8. Snapshot Artifact 清单表（统一用户产物与原生镜像，彻底消除 RC-4 双形态问题）
CREATE TABLE IF NOT EXISTS snapshot_artifacts (
    snapshot_hash     TEXT NOT NULL REFERENCES snapshots(snapshot_hash) ON DELETE CASCADE,
    relative_path     TEXT NOT NULL,                -- 如 plan.md 或 .huma-native/antigravity/conversation.db
    artifact_kind     TEXT NOT NULL CHECK (artifact_kind IN ('user', 'native_mirror', 'context')),
    content_sha256    TEXT NOT NULL,                -- 原始未分块内容的 SHA-256
    size_bytes        INTEGER NOT NULL,
    mime_type         TEXT,
    chunk_hashes_json TEXT NOT NULL,                -- 有序 FastCDC chunk_hash 数组 JSON
    dlp_status        TEXT NOT NULL DEFAULT 'clean'
                      CHECK (dlp_status IN ('clean', 'redacted', 'stripped_by_policy', 'warned')),
    PRIMARY KEY (snapshot_hash, relative_path)
);
CREATE INDEX IF NOT EXISTS idx_snap_art_sha ON snapshot_artifacts(content_sha256);

-- 9. 本地 FastCDC Chunk 缓存与上传状态索引
CREATE TABLE IF NOT EXISTS local_chunks (
    chunk_hash        TEXT PRIMARY KEY,             -- SHA-256 (domain-separated)
    raw_bytes         INTEGER NOT NULL,
    wire_bytes        INTEGER NOT NULL,
    cached_locally    INTEGER NOT NULL DEFAULT 1,   -- 0=仅知云端存在（懒加载未落盘）
    last_accessed_at  TEXT NOT NULL,                -- 支持本地缓存 LRU 清理
    created_at        TEXT NOT NULL
);

-- 9b. 远端对象存在性缓存表（Phase 2 增量上传零 HEAD/EXISTS 请求，节省 R2/S3 请求费）
CREATE TABLE IF NOT EXISTS remote_objects (
    remote_name       TEXT NOT NULL,
    object_kind       TEXT NOT NULL CHECK (object_kind IN ('chunk', 'pack', 'wal', 'epoch')),
    object_hash       TEXT NOT NULL,
    wire_bytes        INTEGER NOT NULL,
    synced_at         TEXT NOT NULL,
    PRIMARY KEY (remote_name, object_kind, object_hash)
);
CREATE INDEX IF NOT EXISTS idx_remote_objects_remote_kind
    ON remote_objects(remote_name, object_kind);

-- 10. Session 标签 OR-Set 表（Add-Wins 无冲突集合）
CREATE TABLE IF NOT EXISTS session_tags (
    session_id   TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    tag          TEXT NOT NULL,
    added_hlc    TEXT NOT NULL,
    deleted_hlc  TEXT,                              -- 非空且 > added_hlc 表示已删除
    PRIMARY KEY (session_id, tag)
);

-- 11. 远端同步水位游标表（Mode A 按 writer_id，Mode B 按 project_id）
CREATE TABLE IF NOT EXISTS sync_cursors (
    remote_name    TEXT NOT NULL,
    scope_type     TEXT NOT NULL CHECK (scope_type IN ('epoch', 'writer_wal', 'server_project')),
    scope_key      TEXT NOT NULL,
    cursor_value   TEXT NOT NULL,                   -- WAL 文件名 / Epoch ID / server_seq
    updated_at     TEXT NOT NULL,
    PRIMARY KEY (remote_name, scope_type, scope_key)
);

-- 12. 离线出站事件队列表（崩溃安全、支持断网续传与幂等重试）
CREATE TABLE IF NOT EXISTS outbox_events (
    event_id       TEXT PRIMARY KEY,                -- UUIDv7
    event_type     TEXT NOT NULL CHECK (
                       event_type IN ('project_upsert', 'session_upsert', 'head_advance', 'tag_delta', 'pack_ready')
                   ),
    session_id     TEXT,
    head_id        TEXT,
    pack_hash      TEXT,
    payload_json   TEXT NOT NULL,
    hlc            TEXT NOT NULL,
    uploaded_mask  TEXT NOT NULL DEFAULT '{}',      -- remote_name -> uploaded_at（支持多远端）
    created_at     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_outbox_hlc ON outbox_events(hlc ASC);

-- 13. DLP 审计记录表（展示给用户或上报企业审计）
CREATE TABLE IF NOT EXISTS dlp_audit_events (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id     TEXT NOT NULL,
    head_id        TEXT NOT NULL,
    target_kind    TEXT NOT NULL CHECK (target_kind IN ('turn', 'user_artifact', 'native_mirror')),
    target_ref     TEXT NOT NULL,                   -- turn_hash 或 relative_path
    rule_id        TEXT NOT NULL,
    action_taken   TEXT NOT NULL CHECK (action_taken IN ('redacted', 'stripped', 'blocked', 'warned')),
    match_count    INTEGER NOT NULL,
    created_at     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_dlp_audit_session ON dlp_audit_events(session_id, created_at DESC);

-- 14. 本地信封密钥元数据表（仅存 keyId 与加密后 DEK；主口令/私钥存 OS Keychain 或 0600 credentials）
CREATE TABLE IF NOT EXISTS vault_keys (
    key_id           TEXT PRIMARY KEY,              -- 例如 proj:<projectId>:v1
    scope_type       TEXT NOT NULL CHECK (scope_type IN ('vault', 'project', 'session')),
    scope_id         TEXT NOT NULL,
    enc_tier         TEXT NOT NULL CHECK (enc_tier IN ('e2ee_passphrase', 'e2ee_x25519', 'enterprise_kms')),
    wrapped_dek_b64  TEXT NOT NULL,                 -- 被 KEK 封装后的 DEK
    kek_ref          TEXT NOT NULL,                 -- KMS ARN / 公钥指纹 / scrypt-argon2 标识
    status           TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'rotated', 'revoked')),
    created_at       TEXT NOT NULL
);

-- 15. FTS5 全文检索引擎（百万级 Turn 毫秒级检索；trigram 原生支持中英文子串匹配，1-2 字符短中文查询自动退回 LIKE）
CREATE VIRTUAL TABLE IF NOT EXISTS fts_sessions USING fts5(
    session_id UNINDEXED,
    title,
    display_slug,
    tokenize = 'trigram'
);

CREATE VIRTUAL TABLE IF NOT EXISTS fts_turns USING fts5(
    turn_hash UNINDEXED,
    session_id UNINDEXED,
    content_text,
    tokenize = 'trigram'
);
