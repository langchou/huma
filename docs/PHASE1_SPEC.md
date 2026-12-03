# Huma v2 — Phase 1 详细技术规格书（Engineering Spec）

> **上游架构依据**：[ARCHITECTURE_V2.md](file:///Users/jonty/code/huma/docs/ARCHITECTURE_V2.md)（ADR-1 ~ ADR-12）  
> **适用范围**：`v2` 分支 Phase 1（Pure Rust `huma-core` 本地内核 + Tier 1 10 款原生 `huma-adapters` + 通用声明式驱动 + 无 `git` 依赖 `v1 → v2` 迁移器 + `export_git`）  
> **产品边界**：无独立 CLI 二进制；所有核心能力以 Rust Crate 形式供 **Huma Desktop（`apps/desktop/src-tauri` 进程内直调）** 与 **Enterprise Server（`crates/huma-server`）** 共用。  
> **旧 TS 代码清理时机（衔接 ADR-1 与 ADR-11）**：在 `v2` 分支 Phase 1 ~ 1.5 期间暂时保留 `packages/*` 作为只读参考与黄金回归测试对照源；待 33+ Rust Adapter 全量回归通过且 Phase 3 完成 Desktop 进程内切换后，合回 `main` 前一次性删除 `packages/*` 与 Bun/CLI 运行时。

---

## 1. Cargo Workspace 拓扑与依赖选型

### 1.1 Workspace `Cargo.toml` 蓝图

```toml
[workspace]
resolver = "2"
members = [
    "crates/huma-core",
    "crates/huma-storage",
    "crates/huma-adapters",
    "crates/huma-server",
    "apps/desktop/src-tauri",
]

[workspace.package]
version = "2.0.0-alpha.1"
edition = "2021"
rust-version = "1.82"
license = "MIT"
```

### 1.2 Crate 职责与单向依赖图

```mermaid
flowchart BT
    CORE["crates/huma-core (领域模型 / HLC / SQLite / FastCDC CAS / DLP / HUMAENC2 / 迁移器)"]
    ADAPT["crates/huma-adapters (33+ 纯 Rust 适配器 + 通用声明式驱动)"]
    STOR["crates/huma-storage (纯 Rust 对象存储 / Per-Writer WAL / SyncCatalog 客户端)"]
    SRV["crates/huma-server (企业级自托管控制面: Postgres / SQLite / RBAC / SSE)"]
    DESK["apps/desktop/src-tauri (Tauri 2 宿主 + 内置 Tokio 后台托盘同步服务)"]

    ADAPT --> CORE
    STOR --> CORE
    SRV --> CORE
    SRV --> STOR
    DESK --> CORE
    DESK --> ADAPT
    DESK --> STOR
```

### 1.3 Phase 1 核心 Rust 依赖选型（最小化外部系统依赖）

| 能力模块 | 选型 Crate | 关键特性 / 选型理由 |
| :--- | :--- | :--- |
| SQLite 嵌入式引擎 | `rusqlite`（`bundled`, `modern_sqlite`, `fts5`, `backup`） | 静态链接最新 SQLite，零系统动态库差异，原生 FTS5 + WAL + 只读打开第三方 Agent DB |
| UUIDv7 主键 | `uuid`（`v7`, `v4`, `serde`） | 时间有序、B-Tree 局部性极佳、跨机离线零碰撞 |
| 内容分块（CDC） | `fastcdc`（`v2020`） | 极速内容定义分块，`min=64 KiB, avg=256 KiB, max=1 MiB`，对追加写 SQLite/Protobuf 镜像高去重 |
| 压缩 | `zstd` | 压缩比与解压速度全面优于 gzip（`level = 3` 默认，`level = 9` 用于 Epoch Compaction） |
| 哈希与加密 | `sha2`, `hmac`, `aes-gcm`, `argon2`, `scrypt`, `x25519-dalek`, `ed25519-dalek`, `rand`, `zeroize` | `HUMAENC2` 信封加密（AES-256-GCM + Argon2id / X25519 / KMS）+ 兼容解码 v1 `HUMAENC1`（scrypt） |
| 序列化与规范化 | `serde`, `serde_json`, `serde_yaml`, `ciborium`（CBOR，可选） | 规范化 JSON（RFC 8785 JCS 风格键序排序）用于计算确定性 `TurnHash` / `SnapshotHash` |
| DLP 规则引擎 | `regex`, `aho-corasick` | 高性能多模式预过滤 + 精确正则校验，毫秒级扫描大文本与二进制镜像 |
| 异步与文件监听 | `tokio`, `notify`（`macos_fsevent`） | Desktop 进程内后台调度、防抖监听、OS QoS 节流 |
| 错误与日志 | `thiserror`, `tracing` | 结构化可诊断错误码，供 Tauri IPC 直接映射前端多语言提示 |

---

## 2. 核心标识、时钟与哈希规范

### 2.1 标识符（Identifiers）

| 类型 | 格式与生成规则 | 不可变性 |
| :--- | :--- | :--- |
| `OrgId` | 个人模式固定 `"local"`；企业模式为租户 Slug/UUID | 不可变 |
| `ProjectId` | 沿用 v1 指纹规范（`git-<16hex>` / `dir-<16hex>` / `_global`），100% 沿用零系统调用 macOS TCC 词法防护 | 不可变 |
| `SessionId` | **UUIDv7** 标准小写连字符格式（36 字符，如 `01938a7c-4f20-7b1e-9a01-3f5c8e2a1104`）：对带有 `origin_conversation_id` 的原生会话采用**确定性 UUIDv7**（48-bit 首轮 `created_at_ms` + `SHA256("huma:session-id:v2\0" \|\| project_id \|\| "\0" \|\| origin_harness \|\| "\0" \|\| origin_conversation_id)` 填充 74-bit 随机位），保证双端离线冷启动首次导入同一原生会话时天然收敛到同一个 `session_id`；纯新建无原生 ID 会话使用随机 UUIDv7 | 全局唯一、不可变 |
| `HeadId` | 格式：`<sanitized_device_id>:<harness>:<short_nonce_or_branch>`（如 `mac-studio-4a1b:claude-code:main`） | 同一 `(SessionId, HeadId)` 唯一 |
| `ContentHash` | 小写 64 字符 Hex SHA-256（对象前缀区分域分离标签 `domain || 0x00 || payload`） | 内容寻址、不可变 |

### 2.2 混合逻辑时钟（HLC）规范

```rust
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hlc {
    /// UTC 毫秒时间戳（48-bit 有效，可用至公元 10889 年）
    pub physical_ms: u64,
    /// 同毫秒内单调逻辑计数器（16-bit）
    pub logical: u16,
    /// 节点确定性标识（device_id 的 SHA-256 前 8 字节，用于 tie-break）
    pub node_id: [u8; 8],
}
```

- **定长字典序字符串编码（33 字符，可直接作为 SQLite `TEXT` 与对象存储文件名排序）**：
  - `"{physical_ms:012x}-{logical:04x}-{node_id_hex:016x}"`（例如 `01938a7c4f20-0001-a1b2c3d4e5f60708`）。
- **时钟漂移护栏（Clock Skew Guard）**：
  - 接收远端 `remote_hlc` 时，若 `remote_hlc.physical_ms > local_wall_ms + MAX_DRIFT_MS`（默认 `300_000 ms` = 5 分钟），拒绝将该异常物理时间推进本地 HLC（记录告警并夹紧到 `local_wall_ms + MAX_DRIFT_MS`），防止单台系统时钟错误的机器永久压制全局 LWW 字段。

### 2.3 域分离内容哈希（Domain-Separated Hashing）

防止不同类型对象产生跨类型哈希碰撞，所有内容寻址哈希统一加域前缀：

- `TurnHash` = `SHA256(b"huma:turn:v2\0" || canonical_json_bytes(turn_body))`
  - **关键约束（公共前缀收敛）**：`turn_body` 仅包含确定性语义与因果字段（`session_id`、`parent_turn_ids`、`step_index`、`role`、`turn_type`、`source_harness`、`content`、`thinking`、`tool_calls`、`created_at`），**绝不包含本机摄取时刻生成的 `hlc` 或 `source_device`**，确保两台 PC 离线导入同一会话的前 N 轮公共前缀时算出完全相同的 `TurnHash`，使因果 DAG 无重复节点地共享共同祖先。
- `SnapshotHash` = `SHA256(b"huma:snapshot:v2\0" || canonical_json_bytes(snapshot_body))`
- `ChunkHash` = `SHA256(b"huma:chunk:v2\0" || raw_chunk_bytes)`
- `PackHash` = `SHA256(b"huma:pack:v2\0" || uncompressed_pack_bytes)`

---

## 3. 完整 SQLite Schema DDL（`~/.huma/v2/index.db`）

### 3.1 连接初始化 PRAGMA（写连接与只读连接）

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA temp_store = MEMORY;
PRAGMA cache_size = -32000; -- 32 MiB 页缓存
```

### 3.2 完整迁移脚本 `0001_initial_v2.sql`

```sql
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
```

---

## 4. 二进制对象格式与 `HUMAENC2` 信封加密规范

### 4.1 FastCDC 分块规范（`HCHK1`）

- 分块算法：`fastcdc::v2020::FastCDC`
- 固定参数（写入协议常量，**绝不可跨版本修改**，否则破坏跨设备去重率）：
  - `min_size = 65_536`（64 KiB）
  - `avg_size = 262_144`（256 KiB）
  - `max_size = 1_048_576`（1 MiB）
- 小于 64 KiB 的文件（如大多数 `context.md` 与轻量产物）直接形成单 Chunk，零额外分块开销。
- 存储路径：
  - 本地：`~/.huma/v2/objects/chunks/<chunk_hash[0..2]>/<chunk_hash>.hchk`
  - 云端：`v2/objects/chunks/<chunk_hash[0..2]>/<chunk_hash>.hchk`

### 4.2 不可变批处理包格式（`HPACK1`）

为了避免把成千上万条微小 JSON Turn 单独作为 S3/R2 小对象上传（节省 Class A PUT 费用并提升拉取吞吐），单次同步批次的 `TurnObject` 与 `SnapshotObject` 打包为不可变 `.hpack`：

```text
[0..6)    Magic "HPACK1" (6B)
[6]       Version = 0x01 (1B)
[7]       Codec = 0x00 (Raw) | 0x01 (Zstd) (1B)
[8..12)   EntryCount: u32 big-endian (4B)
[12..)    Compressed/Raw stream of length-prefixed records:
            - RecordKind: u8 (0x01 = TurnObject JSON, 0x02 = SnapshotObject JSON, 0x03 = Merge/SynthesizeNote JSON)
            - RecordLen:  u32 big-endian
            - RecordHash: 32B raw SHA-256 (用于解压后逐条校验防篡改)
            - Payload:    UTF-8 Canonical JSON bytes
```

### 4.3 双档信封加密帧格式（`HUMAENC2`）

所有离开本机的 `.hpack`、`.hchk`、`.hwal`、`.hepoch` 在启用加密时统一外包一层 `HUMAENC2`：

```text
[0..8)      Magic "HUMAENC2" (8B)
[8]         FormatVersion = 0x02 (1B)
[9]         TierId (1B):
              0x01 = E2EE Passphrase (Argon2id -> KEK -> Unwrap DEK)
              0x02 = E2EE Multi-Recipient (X25519 + HKDF-SHA256 -> Unwrap DEK)
              0x03 = Enterprise KMS (External KMS Ref -> Unwrap DEK)
[10]        CipherId = 0x01 (AES-256-GCM) (1B)
[11]        CompressionInner = 0x00 (None) | 0x01 (Zstd) (1B)
[12..14)    KeyIdLen: u16 big-endian (2B)
[14..14+K)  KeyId UTF-8 bytes (标识使用哪个 Project/Session DEK，支持密钥轮换)
[..+12)     12B random AES-256-GCM Nonce (每对象独立随机)
[..+16)     16B AES-256-GCM Auth Tag (整段 Header [0..TagStart) 全部作为 AAD 绑定防篡改)
[..EOF)     AES-256-GCM Ciphertext (解密后即为 Zstd 或 Raw 内部载荷)
```

> **历史兼容**：`crates/huma-core/src/crypto/legacy.rs` 保留 `HUMACMP1` 与 `HUMAENC1`（scrypt）只读解码器，保证从 v1 迁移加密存量数据时无缝读取。

### 4.4 Per-Writer WAL 事件段格式（`HWAL1`）

虽然 Mode A 远端同步在 Phase 2 实现，但事件结构必须在 Phase 1 的 `outbox_events` 里先定死，确保 Phase 1 与 Phase 2 零返工。远端 `HWAL1` 严格包含 4 种幂等域事件（`project_upsert`、`session_upsert`、`head_advance`、`tag_delta`；本地 `pack_ready` 仅用于本机 outbox 打包状态流转，不写入远端 WAL），其中 `head_advance.requiredChunks` 作为该快照关联 Chunk 的 GC/预取汇总索引（权威清单以 `.hpack` 内 `SnapshotObject` 为准）：

```json
{
  "format": "HWAL1",
  "writerDeviceId": "mac-studio-4a1b",
  "hlcMin": "01938a7c4f20-0000-a1b2c3d4e5f60708",
  "hlcMax": "01938a7c9100-0003-a1b2c3d4e5f60708",
  "events": [
    {
      "eventId": "01938a7c-9100-7001-8000-000000000001",
      "hlc": "01938a7c9100-0003-a1b2c3d4e5f60708",
      "kind": "head_advance",
      "projectId": "git-8f91a2c3d4e5f607",
      "sessionId": "01938a7c-4f20-7b1e-9a01-3f5c8e2a1104",
      "headId": "mac-studio-4a1b:antigravity:main",
      "harness": "antigravity",
      "sourceConversationId": "30022993-50c4-40a8-90b7-8dd6a2e688be",
      "snapshotHash": "...",
      "tipTurnHash": "...",
      "packHash": "...",
      "requiredChunks": ["..."],
      "forkedFrom": null
    }
  ]
}
```
> 其余 3 种 `HWAL1` 事件负载：
> - `project_upsert`: `{ projectId, orgId, name, kind, gitRootCommit, gitRemoteUrl, harnesses, createdAt }`
> - `session_upsert`: `{ projectId, sessionId, displaySlug, title, originHarness, originConversationId, originDeviceId, visibility, archived, createdAt }`
> - `tag_delta`: `{ sessionId, tag, op: "add" | "remove" }`

---

## 5. 核心 Rust Trait 接口契约

所有跨 crate 边界严格通过以下 Trait 隔离，确保单元测试可 100% 内存 Mock，且 Mode A / Mode B / Desktop / Server 零耦合。

### 5.1 `crates/huma-core` 核心接口

```rust
/// 1. 前置分层 DLP 扫描与脱敏引擎
pub trait DlpScanner: Send + Sync {
    /// 对结构化 Turn / 文本 Artifact 做确定性预脱敏
    fn sanitize_text(&self, text: &str, policy: &DlpPolicy) -> DlpTextResult;

    /// 对不透明原生二进制镜像（.db / .pb）执行只读扫描，绝不原地修改字节
    fn inspect_binary(&self, bytes: &[u8], policy: &DlpPolicy) -> DlpBinaryVerdict;
}

pub enum DlpBinaryVerdict {
    Clean,
    Matched { findings: Vec<DlpFinding>, recommended_action: DlpBinaryAction },
}

pub enum DlpBinaryAction {
    AllowWithWarning, // 个人私有 E2EE 桶配置告警放行
    StripMirror,      // 企业默认：剥离原生镜像，仅上传脱敏 Turn
    BlockSession,     // 严格合规策略：阻断上传
}

/// 2. 双档 HUMAENC2 密钥提供方（本地 E2EE / X25519 / 企业 KMS 统一抽象）
#[async_trait::async_trait]
pub trait KeyProvider: Send + Sync {
    async fn active_dek(&self, scope: &KeyScope) -> CoreResult<ActiveDek>;
    async fn resolve_dek(&self, key_id: &str) -> CoreResult<[u8; 32]>;
    async fn rotate_dek(&self, scope: &KeyScope) -> CoreResult<ActiveDek>;
}

/// 3. 内容寻址存储接口（FastCDC Chunk + HPACK1）
pub trait CasStore: Send + Sync {
    fn put_blob_chunked(&self, raw: &[u8]) -> CoreResult<ChunkedBlobReceipt>;
    fn read_blob_from_chunks(&self, chunk_hashes: &[String]) -> CoreResult<Option<Vec<u8>>>;
    fn has_chunk(&self, chunk_hash: &str) -> bool;
    fn write_pack(&self, entries: &[PackEntry]) -> CoreResult<PackReceipt>;
    fn read_pack(&self, pack_hash: &str) -> CoreResult<Option<Vec<PackEntry>>>;
}
```

### 5.2 `crates/huma-adapters` 核心接口

```rust
#[async_trait::async_trait]
pub trait HarnessAdapter: Send + Sync {
    fn id(&self) -> HarnessId;
    fn display_name(&self) -> &'static str;

    /// 零 TCC 弹窗探测（先过 is_macos_tcc_protected_path）
    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection>;

    /// 轻量枚举本机活会话（仅读元数据与 mtime，不解析大正文）
    async fn list_sessions(&self, filter: &ListFilter) -> AdapterResult<Vec<LiveSessionSummary>>;

    /// 导出完整增量会话（只读模式打开 SQLite，自动处理 WAL 快照）
    async fn export_session(
        &self,
        conversation_id: &str,
        opts: &ExportOptions,
    ) -> AdapterResult<ExportedSession>;

    /// 将任意 SessionHead 的历史快照还原到本机 Harness
    /// 若 target_conversation_id 指定了新的 fork ID，则不覆盖父 Head 的原生会话
    async fn restore_head(
        &self,
        snapshot: &HydratedHeadSnapshot,
        opts: &RestoreOptions,
    ) -> AdapterResult<RestoreResult>;
}
```

### 5.3 `crates/huma-storage` 核心接口（为 Phase 2 & Phase 4 预留完整边界）

```rust
/// 底层不可变对象存储（纯 Rust S3 / R2 / OSS / WebDAV / GDrive / Local / 可选 rclone）
#[async_trait::async_trait]
pub trait ObjectStore: Send + Sync {
    fn kind(&self) -> RemoteKind;
    fn supports_conditional_put(&self) -> bool;

    async fn verify(&self) -> StorageResult<VerifyReport>;
    async fn get(&self, key: &str) -> StorageResult<Option<ObjectPayload>>;
    async fn put(&self, key: &str, bytes: Vec<u8>, opts: PutOptions) -> StorageResult<PutReceipt>;
    async fn exists(&self, key: &str) -> StorageResult<bool>;
    async fn list_prefix(&self, prefix: &str) -> StorageResult<Vec<ObjectMeta>>;
    async fn delete(&self, key: &str) -> StorageResult<()>; // 仅显式 GC 调用，日常同步永不调用
}

/// 可插拔目录控制面（Mode A Per-Writer WAL 与 Mode B huma-server 实现同一 Trait）
#[async_trait::async_trait]
pub trait SyncCatalog: Send + Sync {
    async fn push_events(&self, batch: PushBatch) -> StorageResult<PushAck>;
    async fn pull_events(&self, cursor: &SyncCursorSet) -> StorageResult<PullBatch>;
    async fn fetch_pack(&self, pack_hash: &str) -> StorageResult<Vec<u8>>;
    async fn fetch_chunks(&self, chunk_hashes: &[String]) -> StorageResult<Vec<(String, Vec<u8>)>>;
    async fn compact_explicit(&self, opts: CompactOptions) -> StorageResult<CompactReport>;
    async fn gc_explicit(&self, opts: GcOptions) -> StorageResult<GcReport>;
}
```

---

## 6. 摄取、Device Affinity 路由与多 Head 写入状态机

这是彻底消灭「PC 1 长任务 + PC 2 并发新增/续写」冲突的核心算法（在 `huma_core::ingest::ingest_exported_session` 中实现）：

```text
输入: exported: ExportedSession, current_device_id: &str, dlp_policy: &DlpPolicy, kind: SnapshotKind

Step 1 [项目指纹解析]:
  - 调用纯词法 is_macos_tcc_protected_path(exported.project_path)
  - 解析 ProjectId（Git Root Commit + 标准化 Remote URL），upsert `projects` 表

Step 2 [查找或创建逻辑 Session 与独占 Head（Device Affinity）]:
  1) 查 `local_head_bindings` 匹配 (exported.harness, exported.conversation_id)
     -> 命中：直接路由到已绑定的 (session_id, head_id)！（覆盖本机原生会话与跨 Agent checkout 续写）
  2) 若未命中，查 `session_heads` 是否存在同 (project_id, harness, source_conversation_id)
     -> 若找到且 owner_device_id == current_device_id：复用该 (session_id, head_id) 并回写 binding
     -> 若找到但 owner_device_id != current_device_id（说明另一台 PC 的同一原生会话同步过来了，且本机本地也在独立运行它）：
        在**同一 session_id** 下创建本机新 Head：
        `head_id = "<current_device_id>:<harness>:<short_rand>"`
        `forked_from_head_id = remote_head.head_id`
        `forked_from_turn_hash = latest_common_turn_hash(remote_head, exported.turns)`
        `fork_reason = "concurrent-continuation"`
        写入 `local_head_bindings`！
  3) 均未命中：分配 `session_id`（有原生 `conversation_id` 时按 `created_at_ms + SHA256(project_id, harness, conversation_id)` 生成确定性 UUIDv7，纯新建无原生 ID 时生成随机 UUIDv7）+ 初始 Head `head_id = "<current_device_id>:<harness>:main"`，写入 `sessions` / `session_heads` / `local_head_bindings`

Step 3 [前置 DLP 扫描与增量 Turn 写入]:
  - 先沿当前 `head_id` 的 `tip_turn_hash` 回溯本 Head 祖先链上的 `(turn_hash, step_index)` 集合（**严格按当前 Head 祖先链去重，绝不跨同 Session 的其他分叉 Head 去重**）
  - 对每条新增 Turn：
    * 执行 `dlp.sanitize_text()` 脱敏 content / thinking / toolCalls
    * 分配单调 `hlc = clock.tick()`（仅写入行元数据，不参与 `turn_hash` 计算）
    * `parent_turn_ids = [prev_head_tip_turn_hash]`（形成严格因果链表）
    * 计算确定性 `turn_hash`（不含 `hlc`/`source_device`，共享前缀节点天然同哈希收敛），写入 `turns`、`turn_parents`、`fts_turns`

Step 4 [分层 Artifact 与原生镜像捕获]:
  - 用户文本 Artifact：先经 `dlp.sanitize_text()`，FastCDC 分块存入 `local_chunks`
  - 原生二进制镜像（`.db` / `.pb`）：
    * 若本次为高频中间 `SnapshotKind::Auto` 且内容未跨 Checkpoint/同步上传边界：跳过二进制打包，仅推进 `turns` 与文本快照（省 CPU/IO）
    * 若本次为 `HeadLatest` / `Checkpoint` / `Fork`：
      - 执行 `dlp.inspect_binary(raw_bytes)`
      - Clean / AllowWithWarning -> FastCDC 分块入库（仅增量写入变化的 256 KiB chunks！）
      - StripMirror -> 丢弃二进制字节，标记 `dlp_status = 'stripped_by_policy'`，`native_mirror_redacted = 1`，写 `dlp_audit_events`

Step 5 [单事务提交 Snapshot + 推进 Head + 写 Outbox]:
  - 在单个 SQLite `IMMEDIATE` 事务内原子写入 `snapshots`、`snapshot_artifacts`、更新 `session_heads`、追加 `outbox_events`
  - 向上层 Desktop 发射进程内事件 `HumaEvent::HeadUpdated { session_id, head_id, turns_added }`
```

### 多 Head 还原（Desktop Restore）的防覆盖规则
- 当用户要在当前机器把同一 Session 的 **Head A（PC 1）** 和 **Head B（PC 2）** 都还原到同一个本地 Agent（如 Antigravity 或 Claude Code）时：
  - 若目标 Harness 本地不存在 `head.source_conversation_id`，可直接沿用；
  - 若本地已存在另一条 Head 占用了同一个 `source_conversation_id`（或用户选择「另存为新对话」），引擎自动生成确定性衍生 ID（如 `uuid_v5(head_id)`），调用 `adapter.restore_head(..., target_conversation_id = derived_id)`，并立刻把 `(target_harness, derived_id) -> (session_id, new_or_target_head_id)` 写入 `local_head_bindings`！
  - 结果：**任意两个 Head 都能在 33+ 款单 Head Harness 中 100% 无覆盖并存，且后续继续对话会自动回流到正确的 Head。**

---

## 7. `crates/huma-adapters` 两梯队 Rust 移植规划（ADR-11）

### 7.1 通用声明式驱动框架（`crates/huma-adapters/src/generic/`）
将 v1 中大量重复的 JSONL / SQLite 读取逻辑抽象为 2 套可配置 Rust 驱动：
1. `JsonlSessionDriver`：支持路径模式发现、字段映射、tool_call/thinking 提取、CWD 解析、增量 mtime 快跳过与原生 JSONL 写回；
2. `SqliteSessionDriver`：统一只读打开（`SQLITE_OPEN_READ_ONLY` + 自动处理 `-wal` 快照副本，绝不锁正在运行的 Agent 进程）、表结构探测与行转 Turn 映射。

### 7.2 Tier 1（Phase 1 首批原生实现 — 10 款核心主力）

| 序号 | Harness ID | 关键技术要点（对照 v1 黄金测试） |
| :--- | :--- | :--- |
| 1 | `antigravity` | 双通道去重（`antigravity` / `antigravity-insiders`）、只读 `conversation_summaries.db`、Protobuf wire 解析器（`proto_wire.rs`）、`.db`/`.pb` 原生镜像提取与还原 |
| 2 | `agy-cli` | `~/.gemini/antigravity-cli` 原生镜像、annotations.pbtxt 与桌面端互导 |
| 3 | `claude-code` | `~/.claude/projects/<encoded>/` JSONL、`parentUuid` 链、sidechain 过滤与原生写回 |
| 4 | `codex` | `~/.codex/sessions/` rollout JSONL envelope 解析与还原 |
| 5 | `gemini-cli` | `.json` / `.jsonl` 会话摄取与防误报探测 |
| 6 | `opencode` | v2 SQLite（含 `parent_id` 父子会话）+ legacy JSON 双兼容 |
| 7 | `cursor` | SQLite workspace storage 只读解析与还原 |
| 8 | `pi` | 树状 JSONL（`parentId` / `branch_summary`），**原生支持将 Huma 多 Head 还原为 Pi 单文件多分支树** |
| 9 | `pi-desktop` | Pi Desktop SQLite + JSONL 双向适配 |
| 10 | `kimi` | `~/.kimi` wire/context 解析与 state 标题提取 |

### 7.3 Tier 2（Phase 1.5 基于通用驱动全量补齐 — 剩余 23+ 款）
`zcode`, `workbuddy`, `workbuddy-ai`, `codebuddy`, `claude-desktop`, `omp`, `cline`, `droid`, `grok`, `qoder`, `qoder-cn`, `dsh`, `hermes`, `devin`, `minimax-code`, `stepcode`, `catpaw`, `dim`, `liveagent`, `alma`, `openmausbot`, `raft`, `cindy` —— 全部在合回 `main` 前通过黄金回归测试，确保 33+ Agent 零回退。

---

## 8. 无 `git` 依赖的 `v1 → v2` 迁移器与 `export_git` 规格

### 8.1 `huma_core::migrate::migrate_v1_repo(v1_home, v2_store, progress_cb)`
- **零 `git` 子进程依赖**：直接遍历文件系统：
  1. 读取 `~/.huma/config.json`（保留 `deviceId`、`remotes` 配置与 `harnesses` 开关）与 `device-paths.json`；
  2. 扫描 `~/.huma/repo/projects/*/project.yaml` 写入 v2 `projects` 表；
  3. 扫描每个项目下 `sessions/*/meta.yaml`、`turns/*.json`、`artifacts/**`、`context.md`、`merges/*.json`：
     - 每个 v1 session 分配确定性 UUIDv7（基于原 `createdAt` + 原 `meta.id` 哈希，支持断点重跑幂等！）；
     - 还原 `turns` 因果链表并写入 `fts_turns`；
     - 若 artifact 为 `.huma-blob.json`，直接从 `~/.huma/cache/blobs/sha256/<p>/<sha>` 读取原始字节并做 FastCDC 分块入库（若缓存缺失则标记 `native_mirror_hydrated = 0` 待后续按需补拉）；
  4. 写入 `~/.huma/v2/.migrated-from-v1.json` 校验报告（记录原/新 session 数、turn 数、blob 校验和）；
  5. **绝不删除 `~/.huma/repo/`**（由用户在 Desktop 确认迁移无误后再手动归档或清理）。

### 8.2 `huma_core::export::export_to_git_layout(v2_store, project_id, out_dir)`
- 面向偏好纯文本审查/外部备份的用户，从 Desktop 一键将任意项目（或单条 Session 的全部 Head）导出为人类可读的目录树：
  - `project.yaml`
  - `sessions/<display_slug>_<id8>/meta.yaml`
  - `sessions/<display_slug>_<id8>/heads/<head_id>/turns/*.json`
  - `sessions/<display_slug>_<id8>/heads/<head_id>/context.md`
  - `sessions/<display_slug>_<id8>/heads/<head_id>/artifacts/*`

---

## 9. Phase 1 验收测试矩阵（Acceptance Criteria）

| 测试类别 | 场景与断言 | 目标指标 |
| :--- | :--- | :--- |
| **并发与分叉正确性** | ① 双 PC 同项目并发新建纯中文标题会话（`"帮我重构支付"` vs `"排查登录超时"`）→ 2 个独立 UUIDv7 Session，0 碰撞；<br>② 双 PC 并发续写同一 `conv-123`（PC 1 长任务 50 轮 + `.db A`，PC 2 10 轮 + `.db B`）→ 同 `sessionId` 下 2 个独立 Head，`.db A` 与 `.db B` 100% 各自完整无覆盖；<br>③ 跨 Agent 接力（Antigravity → checkout 到 Claude Code 续写）→ 同 `sessionId` 下挂载 2 个不同 `harness` 的 Head；<br>④ 后续双 PC 继续各自追加 20 轮 → Device Affinity 精确路由，0 重复分叉 | 100% 通过，零数据丢失、零轮次交错 |
| **性能基准（Benchmark）** | 灌入 100,000 条 Session、1,000,000 条 Turn 到 `index.db`：测试列表分页查询、多 Head 树展开、FTS5 全文搜索 | 列表首屏 `< 10ms`；FTS5 关键词检索 `< 30ms` |
| **FastCDC 去重率** | 模拟 20 MB SQLite `conversation.db` 连续追加 20 次对话轮次并执行 FastCDC 分块 | 增量新增 Chunk 流量较整文件上传降低 `> 75%` |
| **安全与 DLP** | ① Turn 中含 AWS/OpenAI/GitHub/PEM 私钥 → 写入前 100% 脱敏；<br>② 含明文 Key 的模拟 `.db` 在企业模式下自动 `StripMirror`（不入 CAS），个人 E2EE 模式按配置放行告警；<br>③ `HUMAENC2` 密文篡改任意 1 字节 Header 或密文 → AES-GCM 认证必失败；<br>④ 密钥轮换后新对象使用新 `keyId`，旧对象仍可凭旧 DEK 解密 | 0 泄露、0 静默损坏 |
| **TCC 与跨平台安全** | macOS 下路径含 `~/Documents`、`~/Desktop`、`~/Downloads`、`~/Library/Mobile Documents` 及 `/System/Volumes/Data` 变体 → 严格零 `stat`/`exists` 系统调用 | 0 TCC 弹窗 |
| **v1 迁移无损性** | 使用现有 v1 真实/合成 `~/.huma/repo/`（含 `.huma-blob.json`、大文件与 `merges/`）跑 `migrate_v1_repo` 两遍（验证幂等） | Session/Turn/Artifact 数量与内容 SHA-256 100% 一致 |
