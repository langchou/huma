//! Tier 1 Adapter #7: `cursor` (Cursor Editor & Cursor CLI).
//!
//! Features:
//! - Honors `CURSOR_CONFIG_DIR` (`~/.cursor`) and `CURSOR_USER_DATA_DIR` (or OS App Data `Cursor/User`)
//! - Reads all 3 Cursor session sources (deduplicated by `session_id` keeping newer `updated_at`):
//!   1. Cursor Workspace & Global Storage SQLite (`User/workspaceStorage/<hash>/state.vscdb` +
//!      `workspace.json` CWD extraction + `User/globalStorage/state.vscdb` `ItemTable` / `cursorDiskKV`
//!      composer & bubble turn parsing, strictly read-only with WAL fallback)
//!   2. Cursor CLI SQLite (`~/.cursor/chats/<md5>/<chatId>/{store.db, meta.json}`, including
//!      hex-encoded `meta.value`, BLOB `blobs.data`, and fallback `messages` table)
//!   3. Cursor Editor transcripts (`~/.cursor/projects/*/agent-transcripts/**/*.jsonl`)
//! - Native restore into `~/.cursor/chats/<md5>/<sessionId>/{store.db, meta.json}` with backup,
//!   collision guard, and multi-head `target_conversation_id` coexistence, plus `RestoreMode::Handoff`

use crate::error::{AdapterError, AdapterResult};
use crate::generic::handoff::{create_handoff_restore, materialize_handoff_bundle};
use crate::generic::message_parser::build_turns_from_generic_records;
use crate::generic::sqlite_driver::{
    list_sqlite_columns, list_sqlite_tables, sql_value_to_json, with_readonly_sqlite_or_default,
};
use crate::generic::utils::{
    atomic_write_file, backup_existing_file, canonicalize_path_str, derive_session_title,
    extract_text_from_json, file_url_to_path, filter_turns_since_step, find_binary, find_mac_app,
    is_safe_id, md5_hex, normalize_timestamp, normalize_usage, parse_timestamp_ms,
    paths_match_project, resolve_app_data_dirs, resolve_path_lexical, safe_stat_mtime_iso,
    safe_stat_mtime_ms, sanitize_safe_id, shell_quote_double, synthesize_markdown_context,
    walk_files,
};
use crate::types::{
    AdapterEnv, ExportOptions, ExportedSession, ExportedTurn, HarnessAdapter, HarnessDetection,
    HydratedHeadSnapshot, ListFilter, LiveSessionSummary, RestoreMode, RestoreOptions,
    RestoreResult,
};
use huma_core::ids::HarnessId;
use huma_core::model::{ToolCall, TurnRole, TurnStatus, TurnType};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Default)]
pub struct CursorAdapter {
    pub cursor_dir_override: Option<PathBuf>,
    pub user_data_dir_override: Option<PathBuf>,
}

impl CursorAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_dir(cursor_dir: PathBuf) -> Self {
        Self {
            cursor_dir_override: Some(cursor_dir),
            user_data_dir_override: None,
        }
    }

    pub fn with_dirs(cursor_dir: PathBuf, user_data_dir: PathBuf) -> Self {
        Self {
            cursor_dir_override: Some(cursor_dir),
            user_data_dir_override: Some(user_data_dir),
        }
    }

    /// Returns `(cursor_dir, chats_dir, projects_dir)`.
    pub fn resolve_cli_dirs(&self, env: &AdapterEnv) -> (PathBuf, PathBuf, PathBuf) {
        let cursor_dir = if let Some(ref custom) = self.cursor_dir_override {
            custom.clone()
        } else if let Some(cfg) = env.env_var("CURSOR_CONFIG_DIR") {
            resolve_path_lexical(env, cfg)
        } else {
            env.home_dir.join(".cursor")
        };
        let chats_dir = cursor_dir.join("chats");
        let projects_dir = cursor_dir.join("projects");
        (cursor_dir, chats_dir, projects_dir)
    }

    /// Returns candidate Cursor Electron `User` directories containing `workspaceStorage/` and `globalStorage/`.
    pub fn resolve_user_data_dirs(&self, env: &AdapterEnv) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if !out.contains(&p) {
                out.push(p);
            }
        };

        if let Some(ref custom) = self.user_data_dir_override {
            let user_sub = custom.join("User");
            if !env.is_tcc_protected(&user_sub) && user_sub.is_dir() {
                push_unique(user_sub);
            } else {
                push_unique(custom.clone());
            }
            return out;
        }

        if let Some(override_dir) = env.env_var("CURSOR_USER_DATA_DIR") {
            let resolved = resolve_path_lexical(env, override_dir);
            let user_sub = resolved.join("User");
            if !env.is_tcc_protected(&user_sub) && user_sub.is_dir() {
                push_unique(user_sub);
            } else {
                push_unique(resolved);
            }
            return out;
        }

        for app_dir in resolve_app_data_dirs(env, &["Cursor"]) {
            push_unique(app_dir.join("User"));
        }
        out
    }

    fn load_all_sessions(
        &self,
        env: &AdapterEnv,
        export_opts: &ExportOptions,
    ) -> Vec<ParsedCursorSession> {
        let (_, chats_dir, projects_dir) = self.resolve_cli_dirs(env);
        let mut by_id: HashMap<String, ParsedCursorSession> = HashMap::new();

        let mut add = |parsed: Option<ParsedCursorSession>| {
            let Some(p) = parsed else {
                return;
            };
            if p.turns.is_empty() {
                return;
            }
            let replace = match by_id.get(&p.session_id) {
                None => true,
                Some(prev) => {
                    match p.last_timestamp.cmp(&prev.last_timestamp) {
                        std::cmp::Ordering::Greater => true,
                        std::cmp::Ordering::Equal => p.turns.len() > prev.turns.len(),
                        std::cmp::Ordering::Less => false,
                    }
                }
            };
            if replace {
                by_id.insert(p.session_id.clone(), p);
            }
        };

        // 1. Cursor CLI chats: ~/.cursor/chats/<md5>/<id>/{store.db, meta.json}
        if !env.is_tcc_protected(&chats_dir) && chats_dir.is_dir() {
            if let Ok(md5_entries) = fs::read_dir(&chats_dir) {
                for md5_entry in md5_entries.flatten() {
                    let Ok(ft) = md5_entry.file_type() else {
                        continue;
                    };
                    if !ft.is_dir() {
                        continue;
                    }
                    let md5_path = md5_entry.path();
                    let Ok(sub_entries) = fs::read_dir(&md5_path) else {
                        continue;
                    };
                    for sub in sub_entries.flatten() {
                        let Ok(sft) = sub.file_type() else {
                            continue;
                        };
                        if !sft.is_dir() {
                            continue;
                        }
                        let chat_dir = sub.path();
                        if chat_dir.join("store.db").is_file()
                            || chat_dir.join("meta.json").is_file()
                        {
                            add(parse_cursor_cli_chat_dir(&chat_dir, export_opts));
                        }
                    }
                }
            }
        }

        // 2. Cursor Editor transcripts: ~/.cursor/projects/*/agent-transcripts/**/*.jsonl
        if !env.is_tcc_protected(&projects_dir) && projects_dir.is_dir() {
            if let Ok(proj_entries) = fs::read_dir(&projects_dir) {
                for proj_entry in proj_entries.flatten() {
                    let Ok(ft) = proj_entry.file_type() else {
                        continue;
                    };
                    if !ft.is_dir() {
                        continue;
                    }
                    let transcripts_dir = proj_entry.path().join("agent-transcripts");
                    if !transcripts_dir.is_dir() {
                        continue;
                    }
                    let jsonl_files = walk_files(&transcripts_dir, 5, |_, name| {
                        name.ends_with(".jsonl")
                    });
                    for file_path in jsonl_files {
                        add(parse_cursor_editor_jsonl(&file_path, export_opts));
                    }
                }
            }
        }

        // 3. Cursor Editor Desktop SQLite (`User/workspaceStorage/*/state.vscdb` + `User/globalStorage/state.vscdb`)
        for user_dir in self.resolve_user_data_dirs(env) {
            if env.is_tcc_protected(&user_dir) || !user_dir.is_dir() {
                continue;
            }
            for sess in load_cursor_vscdb_sessions(&user_dir, export_opts) {
                add(Some(sess));
            }
        }

        by_id.into_values().collect()
    }
}

#[derive(Debug, Clone)]
struct ParsedCursorSession {
    session_id: String,
    cwd: Option<String>,
    title: String,
    turns: Vec<ExportedTurn>,
    models_used: Vec<String>,
    first_timestamp: String,
    last_timestamp: String,
    from_sqlite: bool,
    mtime_ms: Option<i64>,
}

/// Decodes plain JSON text, UTF-8 BLOB JSON, or hex-encoded UTF-8 JSON (used by Cursor CLI
/// `store.db`'s `meta` table) into a JSON object.
fn try_parse_json_or_hex_json(raw: &rusqlite::types::ValueRef<'_>) -> Option<Map<String, Value>> {
    match raw {
        rusqlite::types::ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?.trim();
            try_parse_json_or_hex_str(s)
        }
        rusqlite::types::ValueRef::Blob(bytes) => {
            let s = String::from_utf8_lossy(bytes);
            let trimmed = s.trim();
            if trimmed.starts_with('{') {
                if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
                    return Some(map);
                }
            }
            try_parse_json_or_hex_str(trimmed)
        }
        _ => None,
    }
}

fn try_parse_json_or_hex_str(trimmed: &str) -> Option<Map<String, Value>> {
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
        return Some(map);
    }
    if trimmed.len() % 2 == 0 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        if let Ok(decoded_bytes) = hex::decode(trimmed) {
            if let Ok(decoded_str) = String::from_utf8(decoded_bytes) {
                if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(decoded_str.trim()) {
                    return Some(map);
                }
            }
        }
    }
    None
}

fn try_parse_json_value(raw: &rusqlite::types::ValueRef<'_>) -> Option<Value> {
    match raw {
        rusqlite::types::ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?.trim();
            serde_json::from_str::<Value>(s).ok()
        }
        rusqlite::types::ValueRef::Blob(bytes) => {
            let s = String::from_utf8_lossy(bytes);
            serde_json::from_str::<Value>(s.trim()).ok()
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Source 1: Cursor CLI (`~/.cursor/chats/<md5>/<id>/{store.db, meta.json}`)
// ---------------------------------------------------------------------------

fn parse_cursor_cli_chat_dir(
    chat_dir: &Path,
    opts: &ExportOptions,
) -> Option<ParsedCursorSession> {
    let fallback_id = chat_dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "cursor-chat".to_string());
    let meta_json_path = chat_dir.join("meta.json");
    let store_db_path = chat_dir.join("store.db");

    let mut session_id = fallback_id;
    let mut cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut meta_created_at: Option<String> = None;
    let mut meta_updated_at: Option<String> = None;

    if meta_json_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&meta_json_path) {
            if let Ok(Value::Object(meta)) = serde_json::from_str::<Value>(&raw) {
                if let Some(s) = meta
                    .get("agentId")
                    .or_else(|| meta.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    session_id = s.to_string();
                }
                if let Some(s) = meta
                    .get("name")
                    .or_else(|| meta.get("title"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    explicit_title = Some(s.to_string());
                }
                if let Some(s) = meta
                    .get("cwd")
                    .or_else(|| meta.get("workspacePath"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    cwd = Some(s.to_string());
                }
                meta_created_at = meta
                    .get("createdAt")
                    .or_else(|| meta.get("created_at"))
                    .and_then(normalize_timestamp);
                meta_updated_at = meta
                    .get("updatedAt")
                    .or_else(|| meta.get("updated_at"))
                    .and_then(normalize_timestamp);
            }
        }
    }

    let mut records: Vec<Value> = Vec::new();
    if store_db_path.is_file() {
        let db_extracted = with_readonly_sqlite_or_default(
            &store_db_path,
            (
                None::<String>,
                None::<String>,
                None::<String>,
                None::<String>,
                None::<String>,
                Vec::new(),
            ),
            |conn| {
                let tables = list_sqlite_tables(conn);
                let mut db_sid: Option<String> = None;
                let mut db_title: Option<String> = None;
                let mut db_cwd: Option<String> = None;
                let mut db_created: Option<String> = None;
                let mut db_updated: Option<String> = None;
                let mut db_records: Vec<Value> = Vec::new();

                if tables.contains("meta") {
                    let meta_cols = list_sqlite_columns(conn, "meta");
                    if meta_cols.contains("value") {
                        if let Ok(mut stmt) = conn.prepare("SELECT value FROM meta") {
                            if let Ok(mut rows) = stmt.query([]) {
                                while let Ok(Some(row)) = rows.next() {
                                    let Ok(val_ref) = row.get_ref(0) else {
                                        continue;
                                    };
                                    let Some(obj) = try_parse_json_or_hex_json(&val_ref) else {
                                        continue;
                                    };
                                    if let Some(s) = obj
                                        .get("agentId")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        db_sid = Some(s.to_string());
                                    }
                                    if db_title.is_none() {
                                        if let Some(s) = obj
                                            .get("name")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                        {
                                            db_title = Some(s.to_string());
                                        }
                                    }
                                    if db_cwd.is_none() {
                                        if let Some(s) = obj
                                            .get("cwd")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                        {
                                            db_cwd = Some(s.to_string());
                                        }
                                    }
                                    if db_created.is_none() {
                                        db_created =
                                            obj.get("createdAt").and_then(normalize_timestamp);
                                    }
                                    if db_updated.is_none() {
                                        db_updated =
                                            obj.get("updatedAt").and_then(normalize_timestamp);
                                    }
                                }
                            }
                        }
                    }
                }

                if tables.contains("blobs") {
                    let blob_cols = list_sqlite_columns(conn, "blobs");
                    if blob_cols.contains("data") {
                        if let Ok(mut stmt) =
                            conn.prepare("SELECT data FROM blobs ORDER BY rowid ASC")
                        {
                            if let Ok(mut rows) = stmt.query([]) {
                                while let Ok(Some(row)) = rows.next() {
                                    let Ok(val_ref) = row.get_ref(0) else {
                                        continue;
                                    };
                                    let Some(obj) = try_parse_json_or_hex_json(&val_ref) else {
                                        continue;
                                    };
                                    if obj.get("role").and_then(Value::as_str).is_some()
                                        || obj.contains_key("message")
                                    {
                                        db_records.push(Value::Object(obj));
                                    }
                                }
                            }
                        }
                    }
                } else if tables.contains("messages") {
                    let msg_cols = list_sqlite_columns(conn, "messages");
                    let role_expr = if msg_cols.contains("role") {
                        "role"
                    } else {
                        "NULL AS role"
                    };
                    let content_expr = if msg_cols.contains("content") {
                        "content"
                    } else {
                        "NULL AS content"
                    };
                    let model_expr = if msg_cols.contains("model") {
                        "model"
                    } else {
                        "NULL AS model"
                    };
                    let ts_expr = if msg_cols.contains("timestamp") {
                        "timestamp"
                    } else if msg_cols.contains("created_at") {
                        "created_at AS timestamp"
                    } else {
                        "NULL AS timestamp"
                    };
                    let sql = format!(
                        "SELECT {role_expr}, {content_expr}, {model_expr}, {ts_expr} FROM messages ORDER BY rowid ASC"
                    );
                    if let Ok(mut stmt) = conn.prepare(&sql) {
                        if let Ok(mut rows) = stmt.query([]) {
                            while let Ok(Some(row)) = rows.next() {
                                let mut m = Map::new();
                                if let Ok(v) = row.get_ref(0) {
                                    m.insert("role".to_string(), sql_value_to_json(v));
                                }
                                if let Ok(v) = row.get_ref(1) {
                                    m.insert("content".to_string(), sql_value_to_json(v));
                                }
                                if let Ok(v) = row.get_ref(2) {
                                    m.insert("model".to_string(), sql_value_to_json(v));
                                }
                                if let Ok(v) = row.get_ref(3) {
                                    m.insert("timestamp".to_string(), sql_value_to_json(v));
                                }
                                db_records.push(Value::Object(m));
                            }
                        }
                    }
                }

                Ok((db_sid, db_title, db_cwd, db_created, db_updated, db_records))
            },
        );

        if let Some(s) = db_extracted.0 {
            session_id = s;
        }
        if explicit_title.is_none() {
            explicit_title = db_extracted.1;
        }
        if cwd.is_none() {
            cwd = db_extracted.2;
        }
        if meta_created_at.is_none() {
            meta_created_at = db_extracted.3;
        }
        if meta_updated_at.is_none() {
            meta_updated_at = db_extracted.4;
        }
        records = db_extracted.5;
    }

    let built = build_turns_from_generic_records(HarnessId::Cursor, &records, opts);
    let mtime_path = if store_db_path.is_file() {
        &store_db_path
    } else {
        chat_dir
    };
    let mtime_iso = safe_stat_mtime_iso(mtime_path);
    let mtime_ms = safe_stat_mtime_ms(mtime_path);
    let first_timestamp = meta_created_at
        .or(built.first_timestamp)
        .unwrap_or_else(|| mtime_iso.clone());
    let last_timestamp = meta_updated_at
        .or(built.last_timestamp)
        .unwrap_or(mtime_iso);
    let title = derive_session_title(
        &[explicit_title.as_deref(), built.first_user_text.as_deref()],
        "Cursor",
        &session_id,
    );

    Some(ParsedCursorSession {
        session_id,
        cwd,
        title,
        turns: built.turns,
        models_used: built.models_used,
        first_timestamp,
        last_timestamp,
        from_sqlite: store_db_path.is_file(),
        mtime_ms,
    })
}

// ---------------------------------------------------------------------------
// Source 2: Cursor Editor Agent Transcripts (`agent-transcripts/**/*.jsonl`)
// ---------------------------------------------------------------------------

fn parse_cursor_editor_jsonl(
    file_path: &Path,
    opts: &ExportOptions,
) -> Option<ParsedCursorSession> {
    let raw_text = fs::read_to_string(file_path).ok()?;
    let base_id = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent_name = file_path
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let session_id = if base_id == "transcript" || base_id == "messages" {
        if parent_name.is_empty() {
            base_id
        } else {
            parent_name
        }
    } else {
        base_id
    };

    let mut cwd: Option<String> = None;
    let mut explicit_title: Option<String> = None;
    let mut records: Vec<Value> = Vec::new();

    for line in raw_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if cwd.is_none() {
            cwd = obj
                .get("cwd")
                .or_else(|| obj.get("workspacePath"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
        if explicit_title.is_none() {
            explicit_title = obj
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
        records.push(Value::Object(obj));
    }

    let built = build_turns_from_generic_records(HarnessId::Cursor, &records, opts);
    let mtime_iso = safe_stat_mtime_iso(file_path);
    let mtime_ms = safe_stat_mtime_ms(file_path);
    let title = derive_session_title(
        &[explicit_title.as_deref(), built.first_user_text.as_deref()],
        "Cursor",
        &session_id,
    );

    Some(ParsedCursorSession {
        session_id,
        cwd,
        title,
        turns: built.turns,
        models_used: built.models_used,
        first_timestamp: built.first_timestamp.unwrap_or_else(|| mtime_iso.clone()),
        last_timestamp: built.last_timestamp.unwrap_or(mtime_iso),
        from_sqlite: false,
        mtime_ms,
    })
}

// ---------------------------------------------------------------------------
// Source 3: Cursor Desktop `state.vscdb` (`workspaceStorage` + `globalStorage`)
// ---------------------------------------------------------------------------

type JsonObj = Map<String, Value>;
type BubbleKeyMap = HashMap<(String, String), JsonObj>;
type BubblesByComposer = HashMap<String, Vec<(String, JsonObj)>>;

struct VscdbExtracted {
    composers: Vec<JsonObj>,
    aichat_tabs: Vec<JsonObj>,
    bubbles_by_key: BubbleKeyMap,
    bubbles_by_composer: BubblesByComposer,
}

fn read_vscdb_file(db_path: &Path) -> VscdbExtracted {
    let empty = VscdbExtracted {
        composers: Vec::new(),
        aichat_tabs: Vec::new(),
        bubbles_by_key: HashMap::new(),
        bubbles_by_composer: HashMap::new(),
    };
    if !db_path.is_file() {
        return empty;
    }

    with_readonly_sqlite_or_default(db_path, empty, |conn| {
        let tables = list_sqlite_tables(conn);
        let mut composers: Vec<JsonObj> = Vec::new();
        let mut aichat_tabs: Vec<JsonObj> = Vec::new();
        let mut bubbles_by_key: BubbleKeyMap = HashMap::new();
        let mut bubbles_by_composer: BubblesByComposer = HashMap::new();

        if tables.contains("ItemTable") {
            let cols = list_sqlite_columns(conn, "ItemTable");
            if cols.contains("key") && cols.contains("value") {
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT key, value FROM ItemTable WHERE key IN ('composer.composerData', 'workbench.panel.aichat.view.aichat.chatdata')",
                ) {
                    if let Ok(mut rows) = stmt.query([]) {
                        while let Ok(Some(row)) = rows.next() {
                            let Ok(key) = row.get::<_, String>(0) else {
                                continue;
                            };
                            let Ok(val_ref) = row.get_ref(1) else {
                                continue;
                            };
                            let Some(Value::Object(obj)) = try_parse_json_value(&val_ref) else {
                                continue;
                            };
                            if key == "composer.composerData" {
                                if let Some(arr) =
                                    obj.get("allComposers").and_then(Value::as_array)
                                {
                                    for item in arr {
                                        if let Some(c) = item.as_object() {
                                            composers.push(c.clone());
                                        }
                                    }
                                }
                            } else if key == "workbench.panel.aichat.view.aichat.chatdata" {
                                if let Some(tabs) = obj.get("tabs").and_then(Value::as_array) {
                                    for item in tabs {
                                        if let Some(t) = item.as_object() {
                                            aichat_tabs.push(t.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if tables.contains("cursorDiskKV") {
            let cols = list_sqlite_columns(conn, "cursorDiskKV");
            if cols.contains("key") && cols.contains("value") {
                if let Ok(mut stmt) = conn.prepare(
                    "SELECT key, value FROM cursorDiskKV WHERE key LIKE 'composerData:%' OR key LIKE 'bubbleId:%' ORDER BY rowid ASC",
                ) {
                    if let Ok(mut rows) = stmt.query([]) {
                        while let Ok(Some(row)) = rows.next() {
                            let Ok(key) = row.get::<_, String>(0) else {
                                continue;
                            };
                            let Ok(val_ref) = row.get_ref(1) else {
                                continue;
                            };
                            let Some(Value::Object(mut obj)) = try_parse_json_value(&val_ref)
                            else {
                                continue;
                            };
                            if let Some(cid) = key.strip_prefix("composerData:") {
                                if !obj.contains_key("composerId") && !cid.is_empty() {
                                    obj.insert(
                                        "composerId".to_string(),
                                        Value::String(cid.to_string()),
                                    );
                                }
                                composers.push(obj);
                            } else if let Some(rest) = key.strip_prefix("bubbleId:") {
                                if let Some((cid, bid)) = rest.split_once(':') {
                                    if !cid.is_empty() && !bid.is_empty() {
                                        bubbles_by_key
                                            .insert((cid.to_string(), bid.to_string()), obj.clone());
                                        bubbles_by_composer
                                            .entry(cid.to_string())
                                            .or_default()
                                            .push((bid.to_string(), obj));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(VscdbExtracted {
            composers,
            aichat_tabs,
            bubbles_by_key,
            bubbles_by_composer,
        })
    })
}

fn read_workspace_json_cwd(workspace_dir: &Path) -> Option<String> {
    let ws_json = workspace_dir.join("workspace.json");
    let raw = fs::read_to_string(ws_json).ok()?;
    let Value::Object(obj) = serde_json::from_str::<Value>(&raw).ok()? else {
        return None;
    };
    let uri = obj
        .get("folder")
        .or_else(|| obj.get("workspace"))
        .and_then(Value::as_str)?
        .trim();
    if uri.is_empty() {
        return None;
    }
    let decoded = file_url_to_path(uri);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_cursor_bubble_to_turn(
    bubble: &Map<String, Value>,
    seq: u64,
    fallback_ts: &str,
    opts: &ExportOptions,
) -> Option<(ExportedTurn, Option<String>)> {
    let role = match bubble.get("type") {
        Some(Value::Number(n)) if n.as_i64() == Some(1) => TurnRole::User,
        Some(Value::Number(n)) if n.as_i64() == Some(2) => TurnRole::Assistant,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "user" | "human" => TurnRole::User,
            "ai" | "assistant" | "model" | "bot" => TurnRole::Assistant,
            _ => return None,
        },
        _ => match bubble.get("role").and_then(Value::as_str) {
            Some("user") | Some("human") => TurnRole::User,
            Some("ai") | Some("assistant") | Some("model") => TurnRole::Assistant,
            _ => return None,
        },
    };

    let mut text_parts: Vec<String> = Vec::new();
    for key in ["text", "rawText", "content"] {
        if let Some(v) = bubble.get(key) {
            let extracted = extract_text_from_json(v);
            let trimmed = extracted.trim();
            if !trimmed.is_empty() {
                text_parts.push(trimmed.to_string());
                break;
            }
        }
    }

    let thinking = bubble
        .get("thinking")
        .and_then(|v| match v {
            Value::String(s) => Some(s.trim().to_string()),
            Value::Object(m) => m
                .get("text")
                .or_else(|| m.get("thinking"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string()),
            _ => None,
        })
        .filter(|s| !s.is_empty());

    let mut tool_calls: Vec<ToolCall> = Vec::new();
    if let Some(tfd) = bubble.get("toolFormerData").and_then(Value::as_object) {
        let name = tfd
            .get("name")
            .or_else(|| tfd.get("tool"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(tool_name) = name {
            let raw_args = tfd
                .get("params")
                .or_else(|| tfd.get("rawArgs"))
                .or_else(|| tfd.get("arguments"));
            let arguments = raw_args.map(|v| {
                if let Some(s) = v.as_str() {
                    serde_json::from_str::<Value>(s.trim()).unwrap_or_else(|_| v.clone())
                } else {
                    v.clone()
                }
            });
            let output = tfd
                .get("result")
                .or_else(|| tfd.get("output"))
                .filter(|v| !v.is_null())
                .cloned();
            let is_err = tfd
                .get("status")
                .and_then(Value::as_str)
                .map(|s| s.eq_ignore_ascii_case("error") || s.eq_ignore_ascii_case("failed"))
                .unwrap_or(false);
            let error = tfd
                .get("error")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    if is_err {
                        output
                            .as_ref()
                            .map(extract_text_from_json)
                            .filter(|s| !s.trim().is_empty())
                    } else {
                        None
                    }
                });
            let id = tfd
                .get("toolCallId")
                .or_else(|| tfd.get("id"))
                .and_then(Value::as_str)
                .map(ToString::to_string);

            if opts.include_tool_results {
                if let Some(ref out_val) = output {
                    let out_txt = extract_text_from_json(out_val);
                    if !out_txt.trim().is_empty() && text_parts.is_empty() {
                        // Keep tool output attached to ToolCall without polluting main text when assistant text exists
                        let _ = out_txt;
                    }
                }
            }

            tool_calls.push(ToolCall {
                id,
                name: tool_name.to_string(),
                arguments,
                output,
                error,
            });
        }
    }

    let content = text_parts.join("\n\n").trim().to_string();
    if content.is_empty() && thinking.is_none() && tool_calls.is_empty() {
        return None;
    }

    let model = if role == TurnRole::Assistant {
        bubble
            .get("modelInfo")
            .and_then(Value::as_object)
            .and_then(|m| m.get("modelName").or_else(|| m.get("model")))
            .or_else(|| bubble.get("modelType"))
            .or_else(|| bubble.get("model"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    } else {
        None
    };

    let usage = if role == TurnRole::Assistant {
        bubble
            .get("tokenCount")
            .and_then(normalize_usage)
            .or_else(|| bubble.get("usage").and_then(normalize_usage))
    } else {
        None
    };

    let created_at = bubble
        .get("createdAt")
        .and_then(normalize_timestamp)
        .or_else(|| bubble.get("timestamp").and_then(normalize_timestamp))
        .or_else(|| {
            bubble
                .get("timingInfo")
                .and_then(Value::as_object)
                .and_then(|ti| ti.get("clientStartTime"))
                .and_then(normalize_timestamp)
        })
        .unwrap_or_else(|| fallback_ts.to_string());

    let is_tool_only = content.is_empty() && !tool_calls.is_empty();
    let final_content = if !content.is_empty() {
        content
    } else if !tool_calls.is_empty() {
        let names: Vec<&str> = tool_calls.iter().map(|t| t.name.as_str()).collect();
        format!("[Tool calls: {}]", names.join(", "))
    } else {
        "[Thinking]".to_string()
    };

    let native_turn_id = bubble
        .get("bubbleId")
        .or_else(|| bubble.get("id"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let turn = ExportedTurn {
        step_index: Some(seq),
        role,
        turn_type: if is_tool_only {
            TurnType::ToolCall
        } else {
            TurnType::Message
        },
        content: final_content,
        thinking,
        tool_calls,
        model: model.clone(),
        status: TurnStatus::Completed,
        usage,
        code_provenance: None,
        created_at,
        native_turn_id,
        native_parent_turn_id: None,
        metadata: None,
    };

    Some((turn, model))
}

fn build_session_from_composer(
    composer: &JsonObj,
    default_cwd: Option<&str>,
    local_db: &VscdbExtracted,
    global_db: &VscdbExtracted,
    mtime_iso: &str,
    mtime_ms: Option<i64>,
    opts: &ExportOptions,
) -> Option<ParsedCursorSession> {
    let local_bubbles = &local_db.bubbles_by_key;
    let local_by_composer = &local_db.bubbles_by_composer;
    let global_bubbles = &global_db.bubbles_by_key;
    let global_by_composer = &global_db.bubbles_by_composer;
    let composer_id = composer
        .get("composerId")
        .or_else(|| composer.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    let explicit_title = composer
        .get("name")
        .or_else(|| composer.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let cwd = composer
        .get("workspacePath")
        .or_else(|| composer.get("cwd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| default_cwd.map(ToString::to_string));

    let created_ts = composer
        .get("createdAt")
        .and_then(normalize_timestamp)
        .unwrap_or_else(|| mtime_iso.to_string());
    let updated_ts = composer
        .get("lastUpdatedAt")
        .or_else(|| composer.get("updatedAt"))
        .and_then(normalize_timestamp);

    // Collect ordered bubbles: inline `conversation` -> `fullConversationHeadersOnly` -> diskKV list
    let mut bubbles: Vec<Map<String, Value>> = Vec::new();
    if let Some(conv) = composer.get("conversation").and_then(Value::as_array) {
        for item in conv {
            if let Some(b) = item.as_object() {
                bubbles.push(b.clone());
            }
        }
    }

    if bubbles.is_empty() {
        if let Some(headers) = composer
            .get("fullConversationHeadersOnly")
            .and_then(Value::as_array)
        {
            for hdr in headers {
                let Some(hobj) = hdr.as_object() else {
                    continue;
                };
                let Some(bid) = hobj
                    .get("bubbleId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let key = (composer_id.clone(), bid.to_string());
                if let Some(mut b) = local_bubbles
                    .get(&key)
                    .or_else(|| global_bubbles.get(&key))
                    .cloned()
                {
                    if !b.contains_key("type") {
                        if let Some(t) = hobj.get("type") {
                            b.insert("type".to_string(), t.clone());
                        }
                    }
                    bubbles.push(b);
                }
            }
        }
    }

    if bubbles.is_empty() {
        if let Some(list) = local_by_composer
            .get(&composer_id)
            .or_else(|| global_by_composer.get(&composer_id))
        {
            for (_, b) in list {
                bubbles.push(b.clone());
            }
        }
    }

    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut first_user_text: Option<String> = None;
    let mut seq: u64 = 0;

    for b in &bubbles {
        if let Some((turn, model)) = parse_cursor_bubble_to_turn(b, seq + 1, &created_ts, opts) {
            seq += 1;
            if turn.role == TurnRole::User && first_user_text.is_none() && !turn.content.is_empty()
            {
                first_user_text = Some(turn.content.clone());
            }
            if let Some(m) = model {
                models_set.insert(m);
            }
            turns.push(turn);
        }
    }

    if turns.is_empty() {
        return None;
    }

    let first_timestamp = composer
        .get("createdAt")
        .and_then(normalize_timestamp)
        .or_else(|| turns.first().map(|t| t.created_at.clone()))
        .unwrap_or_else(|| mtime_iso.to_string());
    let last_timestamp = updated_ts
        .or_else(|| turns.last().map(|t| t.created_at.clone()))
        .unwrap_or_else(|| mtime_iso.to_string());
    let title = derive_session_title(
        &[explicit_title.as_deref(), first_user_text.as_deref()],
        "Cursor",
        &composer_id,
    );

    Some(ParsedCursorSession {
        session_id: composer_id,
        cwd,
        title,
        turns,
        models_used: models_set.into_iter().collect(),
        first_timestamp,
        last_timestamp,
        from_sqlite: true,
        mtime_ms,
    })
}

fn build_session_from_aichat_tab(
    tab: &Map<String, Value>,
    default_cwd: Option<&str>,
    mtime_iso: &str,
    mtime_ms: Option<i64>,
    opts: &ExportOptions,
) -> Option<ParsedCursorSession> {
    let tab_id = tab
        .get("tabId")
        .or_else(|| tab.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let explicit_title = tab
        .get("chatTitle")
        .or_else(|| tab.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let tab_ts = tab
        .get("timestamp")
        .and_then(normalize_timestamp)
        .unwrap_or_else(|| mtime_iso.to_string());

    let bubbles = tab.get("bubbles").and_then(Value::as_array)?;
    let mut turns: Vec<ExportedTurn> = Vec::new();
    let mut models_set: BTreeSet<String> = BTreeSet::new();
    let mut first_user_text: Option<String> = None;
    let mut seq: u64 = 0;

    for item in bubbles {
        let Some(b) = item.as_object() else {
            continue;
        };
        if let Some((turn, model)) = parse_cursor_bubble_to_turn(b, seq + 1, &tab_ts, opts) {
            seq += 1;
            if turn.role == TurnRole::User && first_user_text.is_none() && !turn.content.is_empty()
            {
                first_user_text = Some(turn.content.clone());
            }
            if let Some(m) = model {
                models_set.insert(m);
            }
            turns.push(turn);
        }
    }

    if turns.is_empty() {
        return None;
    }

    let first_timestamp = turns
        .first()
        .map(|t| t.created_at.clone())
        .unwrap_or_else(|| tab_ts.clone());
    let last_timestamp = turns
        .last()
        .map(|t| t.created_at.clone())
        .unwrap_or(tab_ts);
    let title = derive_session_title(
        &[explicit_title.as_deref(), first_user_text.as_deref()],
        "Cursor",
        &tab_id,
    );

    Some(ParsedCursorSession {
        session_id: tab_id,
        cwd: default_cwd.map(ToString::to_string),
        title,
        turns,
        models_used: models_set.into_iter().collect(),
        first_timestamp,
        last_timestamp,
        from_sqlite: true,
        mtime_ms,
    })
}

fn load_cursor_vscdb_sessions(
    user_dir: &Path,
    opts: &ExportOptions,
) -> Vec<ParsedCursorSession> {
    let global_db_path = user_dir.join("globalStorage").join("state.vscdb");
    let global_extracted = read_vscdb_file(&global_db_path);
    let global_mtime_iso = safe_stat_mtime_iso(&global_db_path);
    let global_mtime_ms = safe_stat_mtime_ms(&global_db_path);

    let mut sessions: Vec<ParsedCursorSession> = Vec::new();
    let mut composer_cwd_hints: HashMap<String, String> = HashMap::new();

    // Scan workspaceStorage/<hash>/{workspace.json, state.vscdb}
    let ws_root = user_dir.join("workspaceStorage");
    if ws_root.is_dir() {
        if let Ok(entries) = fs::read_dir(&ws_root) {
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_dir() {
                    continue;
                }
                let ws_dir = entry.path();
                let ws_db = ws_dir.join("state.vscdb");
                if !ws_db.is_file() {
                    continue;
                }
                let ws_cwd = read_workspace_json_cwd(&ws_dir);
                let ws_mtime_iso = safe_stat_mtime_iso(&ws_db);
                let ws_mtime_ms = safe_stat_mtime_ms(&ws_db);
                let ws_extracted = read_vscdb_file(&ws_db);

                for comp in &ws_extracted.composers {
                    if let Some(cid) = comp
                        .get("composerId")
                        .or_else(|| comp.get("id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if let Some(ref c) = ws_cwd {
                            composer_cwd_hints.insert(cid.to_string(), c.clone());
                        }
                    }
                    if let Some(sess) = build_session_from_composer(
                        comp,
                        ws_cwd.as_deref(),
                        &ws_extracted,
                        &global_extracted,
                        &ws_mtime_iso,
                        ws_mtime_ms,
                        opts,
                    ) {
                        sessions.push(sess);
                    }
                }

                for tab in &ws_extracted.aichat_tabs {
                    if let Some(sess) = build_session_from_aichat_tab(
                        tab,
                        ws_cwd.as_deref(),
                        &ws_mtime_iso,
                        ws_mtime_ms,
                        opts,
                    ) {
                        sessions.push(sess);
                    }
                }
            }
        }
    }

    // Also process globalStorage composers (using workspace CWD hints when known)
    for comp in &global_extracted.composers {
        let hint_cwd = comp
            .get("composerId")
            .or_else(|| comp.get("id"))
            .and_then(Value::as_str)
            .and_then(|cid| composer_cwd_hints.get(cid.trim()))
            .map(String::as_str);
        if let Some(sess) = build_session_from_composer(
            comp,
            hint_cwd,
            &global_extracted,
            &global_extracted,
            &global_mtime_iso,
            global_mtime_ms,
            opts,
        ) {
            sessions.push(sess);
        }
    }

    for tab in &global_extracted.aichat_tabs {
        if let Some(sess) = build_session_from_aichat_tab(
            tab,
            None,
            &global_mtime_iso,
            global_mtime_ms,
            opts,
        ) {
            sessions.push(sess);
        }
    }

    sessions
}

// ---------------------------------------------------------------------------
// Native Restore (`~/.cursor/chats/<md5>/<sessionId>/{store.db, meta.json}`)
// ---------------------------------------------------------------------------

fn is_synthetic_tool_placeholder(content: &str, tool_calls: &[ToolCall]) -> bool {
    if tool_calls.is_empty() {
        return false;
    }
    let trimmed = content.trim();
    (trimmed.starts_with("[Tool call") && trimmed.ends_with(']')) || trimmed == "[Thinking]"
}

fn write_cursor_native_chat_store(
    chats_dir: &Path,
    session_id: &str,
    target_cwd: &str,
    snapshot: &HydratedHeadSnapshot,
    force: bool,
) -> AdapterResult<(PathBuf, Option<PathBuf>)> {
    let cwd_hash = md5_hex(target_cwd.as_bytes());
    let chat_dir = chats_dir.join(&cwd_hash).join(session_id);
    let store_db_path = chat_dir.join("store.db");
    let meta_json_path = chat_dir.join("meta.json");

    if (store_db_path.is_file() || meta_json_path.is_file()) && !force {
        return Err(AdapterError::RestoreFailed {
            harness: HarnessId::Cursor,
            message: format!(
                "Cursor session already exists at \"{}\". Pass force to overwrite it safely.",
                chat_dir.display()
            ),
        });
    }

    let backup_path = backup_existing_file(&chat_dir, &store_db_path, "store", ".db")?;
    fs::create_dir_all(&chat_dir)?;

    let created_ms = parse_timestamp_ms(&snapshot.session.created_at)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
    let updated_ms = parse_timestamp_ms(&snapshot.snapshot.created_at).unwrap_or(created_ms);

    let meta_payload = json!({
        "agentId": session_id,
        "name": snapshot.session.title,
        "cwd": target_cwd,
        "createdAt": created_ms,
        "updatedAt": updated_ms,
    });
    let meta_pretty = format!("{}\n", serde_json::to_string_pretty(&meta_payload)?);
    atomic_write_file(&meta_json_path, meta_pretty.as_bytes())?;

    let mut conn = Connection::open(&store_db_path)?;
    let _ = conn.busy_timeout(Duration::from_millis(3000));
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT);
         CREATE TABLE IF NOT EXISTS blobs (id TEXT PRIMARY KEY, data BLOB);",
    )?;

    let meta_hex = hex::encode(serde_json::to_string(&meta_payload)?.as_bytes());
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('0', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [meta_hex],
    )?;
    tx.execute("DELETE FROM blobs", [])?;

    let mut blob_idx: usize = 0;
    for (turn_idx, turn) in snapshot.turns.iter().enumerate() {
        if !matches!(turn.role, TurnRole::User | TurnRole::Assistant) {
            continue;
        }
        blob_idx += 1;
        let blob_id = format!("b{blob_idx:04}_{}", &Uuid::new_v4().simple().to_string()[..8]);

        if turn.role == TurnRole::User {
            let rec = json!({
                "role": "user",
                "content": turn.content,
                "timestamp": turn.created_at,
            });
            let bytes = serde_json::to_vec(&rec)?;
            tx.execute(
                "INSERT INTO blobs (id, data) VALUES (?1, ?2)",
                params![blob_id, bytes],
            )?;
            continue;
        }

        let mut blocks: Vec<Value> = Vec::new();
        if let Some(ref th) = turn.thinking {
            if !th.trim().is_empty() {
                blocks.push(json!({ "type": "thinking", "thinking": th.trim() }));
            }
        }
        let visible_text = if is_synthetic_tool_placeholder(&turn.content, &turn.tool_calls) {
            ""
        } else {
            turn.content.trim()
        };
        if !visible_text.is_empty() {
            blocks.push(json!({ "type": "text", "text": visible_text }));
        }

        let mut emitted_calls: Vec<(String, &ToolCall)> = Vec::new();
        for (tc_idx, tc) in turn.tool_calls.iter().enumerate() {
            let call_id = tc
                .id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("call_{}_{}", turn_idx + 1, tc_idx + 1));
            blocks.push(json!({
                "type": "tool_use",
                "id": call_id,
                "name": tc.name,
                "input": tc.arguments.clone().unwrap_or_else(|| json!({})),
            }));
            emitted_calls.push((call_id, tc));
        }
        if blocks.is_empty() {
            blocks.push(json!({ "type": "text", "text": turn.content }));
        }

        let mut rec = Map::new();
        rec.insert("role".to_string(), Value::String("assistant".to_string()));
        rec.insert("content".to_string(), Value::Array(blocks));
        rec.insert("timestamp".to_string(), Value::String(turn.created_at.clone()));
        if let Some(ref model) = turn.model {
            rec.insert("model".to_string(), Value::String(model.clone()));
        }
        if let Some(ref usage) = turn.usage {
            let mut u = Map::new();
            if let Some(i) = usage.input_tokens {
                u.insert("inputTokens".to_string(), json!(i));
            }
            if let Some(o) = usage.output_tokens {
                u.insert("outputTokens".to_string(), json!(o));
            }
            if let Some(c) = usage.cache_read_tokens {
                u.insert("cacheReadTokens".to_string(), json!(c));
            }
            if let Some(t) = usage.total_tokens {
                u.insert("totalTokens".to_string(), json!(t));
            }
            rec.insert("usage".to_string(), Value::Object(u));
        }

        let bytes = serde_json::to_vec(&Value::Object(rec))?;
        tx.execute(
            "INSERT INTO blobs (id, data) VALUES (?1, ?2)",
            params![blob_id, bytes],
        )?;

        for (call_id, tc) in emitted_calls {
            if tc.output.is_none() && tc.error.is_none() {
                continue;
            }
            blob_idx += 1;
            let tr_blob_id =
                format!("b{blob_idx:04}_{}", &Uuid::new_v4().simple().to_string()[..8]);
            let out_str = if let Some(ref err) = tc.error {
                err.clone()
            } else if let Some(ref out) = tc.output {
                match out {
                    Value::String(s) => s.clone(),
                    other => serde_json::to_string(other).unwrap_or_default(),
                }
            } else {
                String::new()
            };
            let tr_rec = json!({
                "role": "tool",
                "tool_call_id": call_id,
                "is_error": tc.error.is_some(),
                "content": out_str,
                "timestamp": turn.created_at,
            });
            let tr_bytes = serde_json::to_vec(&tr_rec)?;
            tx.execute(
                "INSERT INTO blobs (id, data) VALUES (?1, ?2)",
                params![tr_blob_id, tr_bytes],
            )?;
        }
    }

    tx.commit()?;
    Ok((store_db_path, backup_path))
}

#[async_trait::async_trait]
impl HarnessAdapter for CursorAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Cursor
    }

    fn display_name(&self) -> &'static str {
        "Cursor"
    }

    async fn detect(&self, env: &AdapterEnv) -> AdapterResult<HarnessDetection> {
        let (cursor_dir, chats_dir, projects_dir) = self.resolve_cli_dirs(env);

        if !env.is_tcc_protected(&projects_dir) && projects_dir.is_dir() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(projects_dir),
                details: None,
            });
        }
        if !env.is_tcc_protected(&chats_dir) && chats_dir.is_dir() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(chats_dir),
                details: None,
            });
        }
        let cli_cfg = cursor_dir.join("cli-config.json");
        if !env.is_tcc_protected(&cli_cfg) && cli_cfg.is_file() {
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(cursor_dir),
                details: None,
            });
        }

        for user_dir in self.resolve_user_data_dirs(env) {
            if env.is_tcc_protected(&user_dir) {
                continue;
            }
            let ws_storage = user_dir.join("workspaceStorage");
            if ws_storage.is_dir() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(ws_storage),
                    details: None,
                });
            }
            let global_db = user_dir.join("globalStorage").join("state.vscdb");
            if global_db.is_file() {
                return Ok(HarnessDetection {
                    harness: self.id(),
                    display_name: self.display_name().to_string(),
                    detected: true,
                    data_dir: Some(global_db),
                    details: None,
                });
            }
        }

        if let Some(bin) = find_binary("cursor-agent", env) {
            let data_dir = if !env.is_tcc_protected(&cursor_dir) && cursor_dir.exists() {
                cursor_dir
            } else {
                bin
            };
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(data_dir),
                details: None,
            });
        }

        if let Some(mac_app) = find_mac_app(&["Cursor.app"], env) {
            let data_dir = if !env.is_tcc_protected(&cursor_dir) && cursor_dir.exists() {
                cursor_dir
            } else {
                mac_app
            };
            return Ok(HarnessDetection {
                harness: self.id(),
                display_name: self.display_name().to_string(),
                detected: true,
                data_dir: Some(data_dir),
                details: None,
            });
        }

        Ok(HarnessDetection {
            harness: self.id(),
            display_name: self.display_name().to_string(),
            detected: false,
            data_dir: None,
            details: None,
        })
    }

    async fn list_sessions(&self, filter: &ListFilter) -> AdapterResult<Vec<LiveSessionSummary>> {
        let env = filter.effective_env();
        let default_opts = ExportOptions {
            env: Some(env.clone()),
            include_tool_results: false,
            include_system_messages: false,
            include_native_mirror: false,
            include_full_transcript: false,
            since_step_index: None,
        };

        let sessions = self.load_all_sessions(&env, &default_opts);
        let mut summaries = Vec::new();

        for s in sessions {
            if let Some(ref target_proj) = filter.project_path {
                let Some(ref cand) = s.cwd else {
                    continue;
                };
                if !paths_match_project(&env, cand, target_proj) {
                    continue;
                }
            }
            let updated_mtime_ms = parse_timestamp_ms(&s.last_timestamp).or(s.mtime_ms);
            if let (Some(cutoff), Some(actual)) = (filter.modified_after_ms, updated_mtime_ms) {
                if actual < cutoff {
                    continue;
                }
            }
            summaries.push(LiveSessionSummary {
                harness: self.id(),
                conversation_id: s.session_id,
                title: s.title,
                workspace_paths: s.cwd.iter().cloned().collect(),
                project_path: s.cwd,
                updated_at: s.last_timestamp,
                updated_mtime_ms,
                step_count: Some(s.turns.len() as u64),
                status: None,
                harness_project_id: None,
                parent_conversation_id: None,
                has_transcript: true,
                has_native_store: s.from_sqlite,
            });
        }

        summaries.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        if let Some(limit) = filter.limit.filter(|&l| l > 0) {
            summaries.truncate(limit);
        }
        Ok(summaries)
    }

    async fn export_session(
        &self,
        conversation_id: &str,
        opts: &ExportOptions,
    ) -> AdapterResult<ExportedSession> {
        let env = opts.effective_env();
        let matched = self
            .load_all_sessions(&env, opts)
            .into_iter()
            .find(|s| s.session_id == conversation_id);

        let Some(m) = matched else {
            return Err(AdapterError::ConversationNotFound {
                harness: self.id(),
                conversation_id: conversation_id.to_string(),
            });
        };

        let turns = filter_turns_since_step(m.turns, opts.since_step_index);
        let context_md = synthesize_markdown_context(
            self.id(),
            &m.title,
            &m.session_id,
            m.cwd.as_deref(),
            &m.models_used,
            &turns,
        );
        let metadata = if m.models_used.is_empty() {
            None
        } else {
            Some(json!({ "modelsUsed": m.models_used }))
        };

        Ok(ExportedSession {
            harness: self.id(),
            conversation_id: m.session_id,
            title: m.title,
            workspace_paths: m.cwd.iter().cloned().collect(),
            project_path: m.cwd,
            code_commit_sha: None,
            code_branch: None,
            tags: vec!["cursor".to_string()],
            created_at: m.first_timestamp,
            updated_at: m.last_timestamp,
            turns,
            artifacts: Vec::new(),
            context_markdown: Some(context_md),
            metadata,
        })
    }

    async fn restore_head(
        &self,
        snapshot: &HydratedHeadSnapshot,
        opts: &RestoreOptions,
    ) -> AdapterResult<RestoreResult> {
        let env = opts.effective_env();
        if opts.mode == RestoreMode::Handoff || opts.dry_run {
            return create_handoff_restore(
                self.id(),
                self.display_name(),
                snapshot,
                opts,
                None::<fn(&Path, &Path) -> String>,
                Some("cursor-agent"),
            );
        }

        let (_, chats_dir, _) = self.resolve_cli_dirs(&env);
        if env.is_tcc_protected(&chats_dir) {
            return Err(AdapterError::TccProtectedPath {
                path: chats_dir.display().to_string(),
            });
        }

        let handoff_bundle = materialize_handoff_bundle(&env, snapshot, opts.out_dir.as_deref())?;
        let target_cwd_str = opts
            .target_project_path
            .as_deref()
            .map(|p| canonicalize_path_str(&env, &p.to_string_lossy()))
            .unwrap_or_else(|| canonicalize_path_str(&env, &env.home_dir.to_string_lossy()));

        let session_id = if let Some(explicit) = opts.target_conversation_id.as_deref() {
            sanitize_safe_id(explicit)?
        } else {
            let candidate = snapshot
                .head
                .source_conversation_id
                .as_deref()
                .or(snapshot.session.origin_conversation_id.as_deref());
            if snapshot.head.harness == HarnessId::Cursor {
                if let Some(cid) = candidate.filter(|c| is_safe_id(c)) {
                    cid.trim().to_string()
                } else {
                    Uuid::new_v4().to_string()
                }
            } else {
                Uuid::new_v4().to_string()
            }
        };

        let (store_db_path, backup_path) = write_cursor_native_chat_store(
            &chats_dir,
            &session_id,
            &target_cwd_str,
            snapshot,
            opts.force,
        )?;

        let launch_command = format!(
            "cd {} && cursor-agent --resume {session_id}",
            shell_quote_double(&target_cwd_str)
        );
        let instructions = format!(
            "Restored native Cursor chat store ({} turn(s)) into {}\nResume natively with: {launch_command}",
            snapshot.turns.len(),
            store_db_path.display()
        );

        Ok(RestoreResult {
            harness: self.id(),
            mode: RestoreMode::Native,
            conversation_id: Some(session_id),
            native_path: Some(store_db_path),
            backup_path,
            handoff_path: Some(handoff_bundle.handoff_path),
            launch_command: Some(launch_command),
            instructions,
            warnings: Vec::new(),
        })
    }
}
