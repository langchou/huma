use crate::commands::{
    apply_popover_pinned, build_navigate_event, canonicalize_reveal_target,
    status_response_from_value, validate_external_http_url,
};
use crate::config::{
    apply_harness_overrides, clamp_auto_mirror_mode, clear_remote_credentials,
    compatible_same_harnesses, detect_harnesses_in_home, detect_harnesses_with_context,
    get_harness_auto_mirror_mode, has_remote_credentials, has_remote_encryption,
    list_auto_mirror_enabled_harnesses, list_auto_mirror_harness_modes, load_config,
    load_credentials, load_desktop_prefs, persist_onboarding_completed, persist_onboarding_reset,
    read_resource_profile, requires_native_binary_mirror, resolve_harness_auto_mirror_mode,
    save_credentials, save_desktop_prefs, set_harness_auto_mirror, set_harness_auto_mirror_mode,
    set_harness_enabled, set_language, supports_cross_agent_mirror, supports_native_auto_mirror,
    update_config, validate_resource_profile, write_json_atomic, CredentialsFile,
    HarnessProbeContext, StoredRemoteCredential, HARNESS_DETECTORS, VALID_HARNESSES,
};
use crate::engine::{IngestSessionsParams, V2Engine, DEFAULT_AUTO_MIRROR_PER_CYCLE};
use crate::error::{strip_ansi_escapes, IpcError};
use crate::paths::{
    check_tool_availability, compute_gdrive_oauth_ready, resolve_default_gdrive_client_id,
    validate_cli_value, validate_git_ref_arg, validate_remote_name, validate_safe_segment,
    HumaPaths,
};
use crate::permissions::{
    audit_agent_directories_in_home, audit_directories_safe, build_permissions_status_report,
    is_protected_macos_folder, is_protected_or_symlink_to_protected, macos_fda_probe_paths,
    probe_fda_paths, should_auto_start_daemon,
};
use crate::remotes::{
    compact_remote, gc_remote, get_remote_quota, infer_provider_hint, list_remotes_sync,
    normalize_remote_url_for_provider, push_remote, rotate_remote, set_remote_quota_sync,
    upsert_remote, upsert_remote_sync, validate_and_normalize_quota_policy, verify_remote,
    UpsertRemoteParams,
};
use crate::sync_service::{
    parse_macos_hid_idle_seconds, parse_windows_tasklist_csv_contains_pid,
    resolve_tcc_safe_watch_dirs, stop_legacy_v1_daemon_if_present, SyncService,
};
use crate::tray::{
    compute_popover_position, extract_usable_tray_rect_physical, format_tray_update_label,
    is_tray_sync_enabled, should_hide_popover_on_blur, should_open_update_modal_on_tray_click,
    should_suppress_reopen_after_blur, POPOVER_BLUR_DEBOUNCE_MS, POPOVER_LOGICAL_HEIGHT,
    POPOVER_LOGICAL_WIDTH, POPOVER_WINDOW_LABEL,
};
use crate::types::{
    AutoMirrorMode, AutoMirrorProgressEvent, ConfigPatch, DesktopPrefs, HarnessDetectionItem,
    NavigateEvent, PermissionGrantState, PermissionPane, RemoteQuotaPolicy, RemoteQuotaReport,
    RemoteRotatePolicy, RemoteRotateResult, UninstallExecuteResponse, UninstallOptions,
    UninstallPreviewResponse, UpdatePhase, UpsertRemoteInput, CLOUDFLARE_R2_SAFE_CAP_BYTES,
    GOOGLE_DRIVE_FREE_STORAGE_BYTES, GOOGLE_DRIVE_SAFE_CAP_BYTES,
};
use crate::uninstall::{
    build_unix_uninstall_helper_argv, build_windows_uninstall_helper_args, dir_size_bytes_safe,
    execute_uninstall_files_sync, is_forbidden_uninstall_path, preview_uninstall_with_context,
    unix_uninstall_helper_script, validate_app_uninstall_target,
    validate_cache_or_autostart_target, validate_cli_uninstall_target,
    validate_huma_home_purge_target, windows_uninstall_helper_script,
};
use crate::updater::{
    aggregate_multi_version_changelog, apply_mirror_prefix, build_linux_appimage_relaunch_script,
    build_updater_http_client, compare_semver, extract_localized_markdown, is_version_newer,
    parse_content_range, parse_latest_manifest_json, parse_macos_scutil_proxy, parse_semver,
    parse_sha256_sums, send_safe_get, validate_manifest_asset_url, validate_updater_url,
    RecentReleaseEntry, RollingSpeedTracker, UpdaterManager,
};
use crate::{decide_window_close_action, WindowCloseAction};
use huma_adapters::AdapterEnv;
use std::sync::{Arc, LazyLock};
use tokio::sync::Mutex as AsyncMutex;

static UPDATER_ENV_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use url::Url;

fn setup_temp_huma_home() -> (TempDir, HumaPaths) {
    let dir = TempDir::new().expect("create tempdir");
    let paths = HumaPaths::from_home(dir.path().join(".huma"));
    fs::create_dir_all(&paths.repo_dir).expect("create repo dir");
    (dir, paths)
}

fn write_sample_config(paths: &HumaPaths) {
    let sample = json!({
        "schemaVersion": 1,
        "deviceId": "dev-mac-01",
        "deviceName": "Jonty's Mac",
        "defaultBranch": "main",
        "autoSync": false,
        "defaultRemote": "origin",
        "update": {
            "autoCheck": true,
            "checkIntervalHours": 6,
            "experimentalCustomFlag": "keep-me"
        },
        "harnesses": {
            "antigravity": { "detected": true, "enabled": true, "dataDir": "/tmp/ag" }
        },
        "remotes": {
            "origin": {
                "url": "r2://my-bucket/huma",
                "kind": "s3",
                "accountId": "acct123",
                "updatedAt": "2026-12-01T00:00:00.000Z"
            }
        },
        "unknownTopLevelObject": {
            "nestedKey": 42,
            "tags": ["a", "b"]
        },
        "createdAt": "2026-12-01T00:00:00.000Z",
        "updatedAt": "2026-12-01T00:00:00.000Z"
    });
    write_json_atomic(&paths.config_path, &sample, 0o644).expect("write sample config");
}

// ---------------------------------------------------------------------------
// 1. credentials.json 0600 atomic write/read & zero secret leakage
// ---------------------------------------------------------------------------

#[test]
fn credentials_0600_atomic_write_read_and_no_secret_leakage() {
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    let mut creds = CredentialsFile::default();
    creds.remotes.insert(
        "origin".to_string(),
        StoredRemoteCredential::S3 {
            access_key_id: "AKIA_TEST_KEY".to_string(),
            secret_access_key: "SUPER_SECRET_KEY_VALUE".to_string(),
            session_token: Some("SESSION_TOK".to_string()),
            endpoint: Some("https://acct123.r2.cloudflarestorage.com".to_string()),
            region: Some("auto".to_string()),
            account_id: Some("acct123".to_string()),
            encryption_passphrase: None,
        },
    );
    creds
        .encryption
        .insert("origin".to_string(), "my-e2ee-passphrase".to_string());

    save_credentials(&paths, &creds).expect("save credentials");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&paths.credentials_path)
            .expect("stat credentials")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "credentials.json MUST have strict 0600 mode");
    }

    let loaded = load_credentials(&paths).expect("load credentials");
    assert!(has_remote_credentials(&loaded, "origin"));
    assert!(has_remote_encryption(&loaded, "origin"));

    // Verify list_remotes_sync NEVER returns any secrets in serialized JSON
    let listed = list_remotes_sync(&paths).expect("list remotes");
    assert_eq!(listed.remotes.len(), 1);
    assert_eq!(listed.remotes[0].provider_hint, "r2");
    assert!(listed.remotes[0].has_stored_credentials);
    assert!(listed.remotes[0].has_encryption_passphrase);
    assert!(listed.remotes[0].is_default);

    let json_text = serde_json::to_string(&listed).expect("serialize remotes");
    assert!(!json_text.contains("SUPER_SECRET_KEY_VALUE"));
    assert!(!json_text.contains("AKIA_TEST_KEY"));
    assert!(!json_text.contains("my-e2ee-passphrase"));
    assert!(!json_text.contains("SESSION_TOK"));

    // Clear credentials cleanly
    let (rm_creds, rm_pass) = clear_remote_credentials(&paths, "origin").expect("clear creds");
    assert!(rm_creds);
    assert!(rm_pass);
    let after = load_credentials(&paths).expect("reload creds");
    assert!(!has_remote_credentials(&after, "origin"));
    assert!(!has_remote_encryption(&after, "origin"));
}

#[cfg(unix)]
#[test]
fn atomic_write_refuses_symlinks() {
    let (tmp, _paths) = setup_temp_huma_home();
    let real_target = tmp.path().join("real.json");
    fs::write(&real_target, "{}").unwrap();
    let link_path = tmp.path().join("link.json");
    std::os::unix::fs::symlink(&real_target, &link_path).unwrap();

    let err = write_json_atomic(&link_path, &json!({"a": 1}), 0o600).unwrap_err();
    assert_eq!(err.code, "UNSAFE_PATH");
}

// ---------------------------------------------------------------------------
// 2. config.json unknown-field preservation
// ---------------------------------------------------------------------------

#[test]
fn config_update_preserves_unknown_top_level_and_nested_keys() {
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    let patch = ConfigPatch {
        device_name: Some("Studio Mac".to_string()),
        default_branch: Some("dev".to_string()),
        auto_sync: Some(true),
        default_remote: Some(None), // explicit null clears defaultRemote
        update: Some(json!({
            "mirror": "https://mirror.example.com",
            "autoDownload": false
        })),
        close_to_tray: Some(false),
        daemon_user_stopped: Some(true),
        idle_seconds: None,
        interval_seconds: None,
        resource_profile: None,
    };

    let updated = update_config(&paths, &patch).expect("update config");
    assert_eq!(updated["deviceName"], "Studio Mac");
    assert_eq!(updated["defaultBranch"], "dev");
    assert_eq!(updated["autoSync"], true);
    assert!(updated["defaultRemote"].is_null());
    assert_eq!(updated["update"]["mirror"], "https://mirror.example.com");
    assert_eq!(updated["update"]["autoDownload"], false);
    // Unknown fields preserved!
    assert_eq!(updated["update"]["experimentalCustomFlag"], "keep-me");
    assert_eq!(updated["update"]["checkIntervalHours"], 6);
    assert_eq!(updated["unknownTopLevelObject"]["nestedKey"], 42);
    assert_eq!(updated["unknownTopLevelObject"]["tags"], json!(["a", "b"]));

    // Desktop prefs persisted separately
    let prefs = load_desktop_prefs(&paths);
    assert!(!prefs.close_to_tray);
    assert!(prefs.daemon_user_stopped);

    // Harness toggle and language toggle also preserve unknown keys
    let after_harness = set_harness_enabled(&paths, "codex", false).expect("set harness");
    assert_eq!(after_harness["harnesses"]["codex"]["enabled"], false);
    assert_eq!(after_harness["unknownTopLevelObject"]["nestedKey"], 42);

    let lang_zh = set_language(&paths, "zh-CN").expect("set zh-CN");
    assert_eq!(lang_zh.locale, "zh-CN");
    assert_eq!(lang_zh.saved_language.as_deref(), Some("zh-CN"));

    let lang_auto = set_language(&paths, "auto").expect("reset lang");
    assert!(lang_auto.saved_language.is_none());
    let reloaded = load_config(&paths).expect("reload config");
    assert!(reloaded.get("language").is_none());
    assert_eq!(reloaded["unknownTopLevelObject"]["nestedKey"], 42);
}

#[test]
fn harness_detection_finds_claude_and_codex_in_fake_home() {
    let (tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);
    let fake_home = tmp.path().join("home");
    fs::create_dir_all(fake_home.join(".claude/projects")).unwrap();
    fs::create_dir_all(fake_home.join(".codex/sessions")).unwrap();

    let detected = detect_harnesses_in_home(&paths, &fake_home);
    let claude = detected
        .harnesses
        .iter()
        .find(|h| h.harness == "claude-code")
        .unwrap();
    assert!(claude.detected);
    assert!(claude.enabled);
    assert!(claude.data_dir.is_some());

    let kimi = detected
        .harnesses
        .iter()
        .find(|h| h.harness == "kimi")
        .unwrap();
    assert!(!kimi.detected);
}

// ---------------------------------------------------------------------------
// 3. Multi-version recentReleases changelog aggregation (EN & zh-CN)
// ---------------------------------------------------------------------------

#[test]
fn multi_version_changelog_aggregation_filters_groups_and_tags_versions() {
    let releases = vec![
        RecentReleaseEntry {
            version: "0.3.3".to_string(),
            tag: Some("v0.3.3".to_string()),
            date: Some("2026-12-05".to_string()),
            notes: None,
            notes_by_locale: Some(HashMap::from([
                (
                    "en".to_string(),
                    "### Features\n- Added multi-lane SVG commit DAG\n### Security\n- Fail-closed `SHA256SUMS` verification".to_string(),
                ),
                (
                    "zh-CN".to_string(),
                    "### 新功能\n- 新增多泳道 SVG 提交历史图\n### 安全增强\n- 严格失败关闭的 `SHA256SUMS` 校验".to_string(),
                ),
            ])),
        },
        RecentReleaseEntry {
            version: "0.3.2".to_string(),
            tag: Some("v0.3.2".to_string()),
            date: Some("2026-12-04".to_string()),
            notes: None,
            notes_by_locale: Some(HashMap::from([
                (
                    "en".to_string(),
                    "### Bug Fixes\n- Fixed stale daemon PID cleanup on reboot\n### Improvements\n- Faster session index discovery".to_string(),
                ),
                (
                    "zh-CN".to_string(),
                    "### 问题修复\n- 修复重启后残留守护进程 PID 清理异常\n### 改进与优化\n- 加速会话索引扫描".to_string(),
                ),
            ])),
        },
        RecentReleaseEntry {
            version: "0.3.1".to_string(),
            tag: Some("v0.3.1".to_string()),
            date: Some("2026-12-03".to_string()),
            notes: None,
            notes_by_locale: Some(HashMap::from([
                (
                    "en".to_string(),
                    "### Features\n- Added WebDAV Bearer token support".to_string(),
                ),
                (
                    "zh-CN".to_string(),
                    "### 新功能\n- 新增 WebDAV Bearer 令牌认证".to_string(),
                ),
            ])),
        },
        // Already installed (current == 0.3.0) -> MUST be excluded
        RecentReleaseEntry {
            version: "0.3.0".to_string(),
            tag: Some("v0.3.0".to_string()),
            date: Some("2026-12-02".to_string()),
            notes: None,
            notes_by_locale: Some(HashMap::from([(
                "en".to_string(),
                "### Features\n- Initial desktop release".to_string(),
            )])),
        },
        // Older than current -> MUST be excluded
        RecentReleaseEntry {
            version: "0.2.7".to_string(),
            tag: Some("v0.2.7".to_string()),
            date: Some("2026-12-01".to_string()),
            notes: None,
            notes_by_locale: Some(HashMap::from([(
                "en".to_string(),
                "### Features\n- Old release".to_string(),
            )])),
        },
    ];

    // English aggregation
    let agg_en = aggregate_multi_version_changelog(&releases, None, "0.3.0", "0.3.3", "en");
    assert_eq!(agg_en.stacked_count, 3);
    assert_eq!(agg_en.first_new_version.as_deref(), Some("v0.3.1"));
    assert_eq!(agg_en.latest_version, "0.3.3");
    assert_eq!(agg_en.sections.len(), 4);
    assert_eq!(agg_en.sections[0].title, "Features");
    assert_eq!(agg_en.sections[0].items.len(), 2);
    assert_eq!(agg_en.sections[0].items[0].version, "v0.3.3");
    assert_eq!(agg_en.sections[0].items[1].version, "v0.3.1");
    assert_eq!(agg_en.sections[1].title, "Improvements");
    assert_eq!(agg_en.sections[1].items[0].version, "v0.3.2");
    assert_eq!(agg_en.sections[2].title, "Bug Fixes");
    assert_eq!(agg_en.sections[2].items[0].version, "v0.3.2");
    assert_eq!(agg_en.sections[3].title, "Security");
    assert_eq!(agg_en.sections[3].items[0].version, "v0.3.3");

    // Chinese aggregation
    let agg_zh = aggregate_multi_version_changelog(&releases, None, "0.3.0", "0.3.3", "zh-CN");
    assert_eq!(agg_zh.stacked_count, 3);
    assert_eq!(agg_zh.first_new_version.as_deref(), Some("v0.3.1"));
    let titles: Vec<&str> = agg_zh.sections.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, vec!["新功能", "改进与优化", "问题修复", "安全增强"]);
    assert!(agg_zh.sections[0].items[0].text.contains("SVG"));
    assert_eq!(agg_zh.sections[0].items[0].version, "v0.3.3");
}

#[test]
fn bilingual_markdown_extraction_handles_paired_and_magpie_divider() {
    let paired = "<!-- lang:en -->\nHello world\n<!-- /lang:en -->\n---\n<!-- lang:zh-CN -->\n你好世界\n<!-- /lang:zh-CN -->";
    assert_eq!(extract_localized_markdown(paired, "en"), "Hello world");
    assert_eq!(extract_localized_markdown(paired, "zh-CN"), "你好世界");

    let divider = "English body\n<!-- lang:zh -->\n中文内容";
    assert_eq!(extract_localized_markdown(divider, "en"), "English body");
    assert_eq!(extract_localized_markdown(divider, "zh-CN"), "中文内容");
}

// ---------------------------------------------------------------------------
// 4. Mirror security & canonical host validation
// ---------------------------------------------------------------------------

#[test]
fn canonical_host_and_mirror_security_validation() {
    // Canonical GitHub hosts allowed
    assert!(validate_manifest_asset_url(
        "https://github.com/langchou/huma/releases/download/v0.3.0/Huma-darwin-arm64.zip",
        "Huma-darwin-arm64.zip",
        false,
    )
    .is_ok());
    assert!(validate_manifest_asset_url(
        "https://objects.githubusercontent.com/github-production-release-asset/123",
        "asset",
        false,
    )
    .is_ok());

    // Untrusted third-party host REJECTED for manifest assets / SHA256SUMS
    let untrusted = validate_manifest_asset_url(
        "https://evil-mirror.example.com/Huma-darwin-arm64.zip",
        "Huma-darwin-arm64.zip",
        false,
    )
    .unwrap_err();
    assert_eq!(untrusted.code, "UNTRUSTED_HOST");

    // Non-HTTPS rejected on non-loopback
    assert!(validate_updater_url(
        "http://github.com/langchou/huma/releases/latest/download/latest.json",
        "manifest",
        false,
    )
    .is_err());

    // Embedded credentials rejected
    assert!(validate_updater_url("https://user:pass@github.com/a/b", "manifest", false).is_err());

    // Loopback allowed ONLY when allow_loopback = true
    assert!(validate_manifest_asset_url("http://127.0.0.1:9999/asset.zip", "asset", false).is_err());
    assert!(validate_manifest_asset_url("http://127.0.0.1:9999/asset.zip", "asset", true).is_ok());

    // Mirror prefix rules
    let direct = "https://github.com/langchou/huma/releases/download/v0.3.0/Huma-darwin-arm64.zip";
    let mirrored = apply_mirror_prefix(direct, Some("https://ghfast.top/"), false).unwrap();
    assert_eq!(
        mirrored.as_str(),
        "https://ghfast.top/https://github.com/langchou/huma/releases/download/v0.3.0/Huma-darwin-arm64.zip"
    );
    // Reject HTTP mirror, query injection, and userinfo
    assert!(apply_mirror_prefix(direct, Some("http://insecure.mirror"), false).is_none());
    assert!(apply_mirror_prefix(direct, Some("https://mirror.example.com?x=1"), false).is_none());
    assert!(apply_mirror_prefix(direct, Some("https://u:p@mirror.example.com"), false).is_none());

    // latest.json parser rejects non-canonical asset hosts fail-closed
    let evil_manifest = json!({
        "schemaVersion": 1,
        "version": "0.3.1",
        "tag": "v0.3.1",
        "assets": {
            "Huma-darwin-arm64.zip": {
                "url": "https://attacker.example.com/Huma-darwin-arm64.zip",
                "size": 1234
            }
        }
    });
    let source_url = Url::parse("https://github.com/langchou/huma/releases/latest/download/latest.json").unwrap();
    let err = parse_latest_manifest_json(
        evil_manifest.to_string().as_bytes(),
        "langchou/huma",
        &source_url,
        false,
    )
    .unwrap_err();
    assert_eq!(err.code, "UNTRUSTED_HOST");

    // Valid latest.json with recentReleases wires SHA256SUMS cleanly
    let valid_manifest = json!({
        "schemaVersion": 1,
        "version": "0.3.1",
        "tag": "v0.3.1",
        "checksumsFile": "SHA256SUMS",
        "assets": {
            "Huma-darwin-arm64.zip": {
                "url": "https://github.com/langchou/huma/releases/download/v0.3.1/Huma-darwin-arm64.zip",
                "size": 99999,
                "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }
        },
        "recentReleases": [
            {
                "version": "0.3.1",
                "tag": "v0.3.1",
                "notesByLocale": { "en": "- New feature", "zh-CN": "- 新功能" }
            }
        ]
    });
    let parsed = parse_latest_manifest_json(
        valid_manifest.to_string().as_bytes(),
        "langchou/huma",
        &source_url,
        false,
    )
    .expect("valid manifest");
    assert_eq!(parsed.version, "0.3.1");
    assert_eq!(parsed.recent_releases.len(), 1);
    assert!(parsed.assets.iter().any(|a| a.name == "SHA256SUMS"));
}

// ---------------------------------------------------------------------------
// 5. Strict 206 Content-Range parser & SHA256SUMS parser
// ---------------------------------------------------------------------------

#[test]
fn strict_content_range_parser() {
    assert_eq!(parse_content_range(Some("bytes 0-99/1000")), Some((0, 99, Some(1000))));
    assert_eq!(parse_content_range(Some("BYTES 100-199/*")), Some((100, 199, None)));
    assert_eq!(parse_content_range(Some("  bytes 50-50/51  ")), Some((50, 50, Some(51))));

    // Malformed / adversarial headers MUST fail
    assert_eq!(parse_content_range(None), None);
    assert_eq!(parse_content_range(Some("")), None);
    assert_eq!(parse_content_range(Some("items 0-99/1000")), None);
    assert_eq!(parse_content_range(Some("bytes 100-50/1000")), None); // end < start
    assert_eq!(parse_content_range(Some("bytes 0-1000/1000")), None); // total <= end
    assert_eq!(parse_content_range(Some("bytes -1-50/100")), None);
    assert_eq!(parse_content_range(Some("bytes 0-10/abc")), None);
    assert_eq!(parse_content_range(Some("bytes 0-10")), None);
    assert_eq!(parse_content_range(Some("bytes */1000")), None);
}

#[test]
fn sha256sums_parser_and_semver_comparison() {
    let text = format!(
        "# comment\n{}  Huma-darwin-arm64.zip\n{} *./Huma-linux-x64.AppImage\ninvalid line\n",
        "A".repeat(64),
        "b".repeat(64)
    );
    let map = parse_sha256_sums(&text);
    assert_eq!(map.get("Huma-darwin-arm64.zip").map(String::as_str), Some("a".repeat(64).as_str()));
    assert_eq!(map.get("Huma-linux-x64.AppImage").map(String::as_str), Some("b".repeat(64).as_str()));

    assert!(parse_semver("v0.3.0").is_some());
    assert!(parse_semver("0.3.0-rc.1+build.42").is_some());
    assert!(parse_semver("v0.3").is_none());
    assert!(parse_semver("01.2.3").is_none());
    assert!(is_version_newer("0.3.0", "0.2.7"));
    assert!(is_version_newer("0.3.0", "0.3.0-rc.2"));
    assert_eq!(compare_semver("0.3.0-rc.10", "0.3.0-rc.2"), Some(Ordering::Greater));
    assert!(!is_version_newer("0.2.7", "0.3.0"));
}

// ---------------------------------------------------------------------------
// 6. Updater state transitions, speed tracker, URL/path safety & remote presets
// ---------------------------------------------------------------------------

#[tokio::test]
async fn updater_state_transitions_snooze_skip_and_cancel() {
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    let mgr = UpdaterManager::new(paths.clone(), None, "0.3.0".to_string());
    let initial = mgr.get_state().await;
    assert_eq!(initial.phase, UpdatePhase::Idle);
    assert_eq!(initial.current_version, "0.3.0");
    assert!(initial.snoozed_until.is_none());
    assert!(initial.skipped_version.is_none());

    // Snooze writes to config.json preserving unknown keys
    let snoozed = mgr.snooze(3).await.expect("snooze 3d");
    assert!(snoozed.snoozed_until.is_some());
    let cfg = load_config(&paths).unwrap();
    assert!(cfg["update"]["snoozedUntil"].is_string());
    assert_eq!(cfg["unknownTopLevelObject"]["nestedKey"], 42);

    // Skip version & clear
    let skipped = mgr
        .skip_version(Some("v0.3.5".to_string()))
        .await
        .expect("skip version");
    assert_eq!(skipped.skipped_version.as_deref(), Some("0.3.5"));

    let invalid_skip = mgr.skip_version(Some("not-a-semver".to_string())).await;
    assert!(invalid_skip.is_err());

    let cleared = mgr.skip_version(None).await.expect("clear skip");
    assert!(cleared.skipped_version.is_none());

    // Cancel from Idle stays Idle cleanly
    let cancelled = mgr.cancel_download().await;
    assert_eq!(cancelled.phase, UpdatePhase::Idle);
}

#[test]
fn rolling_speed_tracker_remote_url_normalization_and_safety_guards() {
    let mut tracker = RollingSpeedTracker::new(3);
    let t0 = Instant::now();
    assert_eq!(tracker.record(t0, 0), 0.0);
    let speed = tracker.record(t0 + Duration::from_secs(1), 5_000_000);
    assert!((speed - 5_000_000.0).abs() < 10_000.0);

    // WebDAV normalization strips inline credentials & upgrades https -> webdavs
    let norm_dav = normalize_remote_url_for_provider(
        "webdav",
        "https://alice:topsecret@dav.example.com:8443/huma/",
    )
    .expect("webdav normalize");
    assert_eq!(norm_dav, "webdavs://dav.example.com:8443/huma");
    assert!(!norm_dav.contains("topsecret"));
    assert!(!norm_dav.contains("alice"));

    assert_eq!(
        normalize_remote_url_for_provider("r2", "my-bucket/huma").unwrap(),
        "r2://my-bucket/huma"
    );
    assert_eq!(
        normalize_remote_url_for_provider("cf-r2", "huma-storage").unwrap(),
        "cf-r2://huma-storage"
    );
    assert_eq!(
        normalize_remote_url_for_provider("s3", "bucket/prefix").unwrap(),
        "s3://bucket/prefix"
    );
    assert_eq!(
        normalize_remote_url_for_provider("rclone", "gdrive/huma").unwrap(),
        "rclone://gdrive/huma"
    );
    assert_eq!(infer_provider_hint("git", "/Users/a/backup", None), "local-folder");
    assert_eq!(
        infer_provider_hint("git", "git@github.com:org/repo.git", None),
        "git-remote"
    );

    // Path & argument injection guards
    assert!(validate_safe_segment("../etc", "slug").is_err());
    assert!(validate_safe_segment("a/b", "slug").is_err());
    assert!(validate_safe_segment("valid-slug_1", "slug").is_ok());
    assert!(validate_git_ref_arg("--exec=evil", "ref").is_err());
    assert!(validate_git_ref_arg("origin/main", "ref").is_ok());
    assert!(validate_remote_name("bad name!").is_err());
    assert!(validate_remote_name("origin_1-a.b").is_ok());

    // External URL validation
    assert!(validate_external_http_url("https://github.com/langchou/huma").is_ok());
    assert!(validate_external_http_url("http://localhost:1420").is_ok());
    assert!(validate_external_http_url("file:///etc/passwd").is_err());
    assert!(validate_external_http_url("javascript:alert(1)").is_err());

    // Stale legacy v1 PID cleanup
    let (_tmp, paths) = setup_temp_huma_home();
    fs::write(&paths.daemon_pid_path, "999999999\n").unwrap();
    write_json_atomic(
        &paths.daemon_state_path,
        &json!({ "status": "running", "pid": 999999999, "phase": "watching", "paused": false }),
        0o644,
    )
    .unwrap();
    let stopped_live = stop_legacy_v1_daemon_if_present(&paths);
    assert!(!stopped_live);
    assert!(!paths.daemon_pid_path.exists());
}

#[cfg(target_os = "macos")]
#[test]
fn macos_staged_bundle_validation_checks_plist_and_symlinks() {
    use crate::updater::validate_staged_macos_bundle;
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let app = tmp.path().join("Huma.app");
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    let res_bin = contents.join("Resources").join("bin");
    fs::create_dir_all(&macos).unwrap();
    fs::create_dir_all(&res_bin).unwrap();

    let exec_path = macos.join("Huma");
    fs::write(&exec_path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&exec_path, fs::Permissions::from_mode(0o755)).unwrap();

    let cli_path = res_bin.join("huma");
    fs::write(&cli_path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&cli_path, fs::Permissions::from_mode(0o755)).unwrap();

    let plist_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>dev.huma.menubar</string>
  <key>CFBundleExecutable</key>
  <string>Huma</string>
  <key>CFBundleShortVersionString</key>
  <string>0.3.1</string>
</dict>
</plist>"#;
    fs::write(contents.join("Info.plist"), plist_xml).unwrap();

    // Valid bundle passes (codesign skipped in synthetic unit test)
    assert!(validate_staged_macos_bundle(&app, "0.3.1", false).is_ok());

    // Version mismatch fails closed
    assert!(validate_staged_macos_bundle(&app, "0.3.2", false).is_err());

    // Replacing Contents/Resources/bin/huma with a symlink fails closed
    fs::remove_file(&cli_path).unwrap();
    std::os::unix::fs::symlink("/bin/sh", &cli_path).unwrap();
    assert!(validate_staged_macos_bundle(&app, "0.3.1", false).is_err());
}

#[tokio::test]
async fn updater_check_transitions_idle_checking_available_with_loopback_manifest() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let _env_guard = UPDATER_ENV_LOCK.lock().await;
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://127.0.0.1:{}", addr.port());

    let manifest_body = json!({
        "schemaVersion": 1,
        "version": "0.3.2",
        "tag": "v0.3.2",
        "name": "Huma v0.3.2",
        "publishedAt": "2026-12-05T00:00:00Z",
        "releaseUrl": format!("{base}/release/v0.3.2"),
        "checksumsFile": "SHA256SUMS",
        "assets": {
            "Huma-darwin-arm64.zip": {
                "url": format!("{base}/Huma-darwin-arm64.zip"),
                "size": 12345678
            },
            "Huma-darwin-x64.zip": {
                "url": format!("{base}/Huma-darwin-x64.zip"),
                "size": 12345678
            },
            "Huma-linux-x64.AppImage": {
                "url": format!("{base}/Huma-linux-x64.AppImage"),
                "size": 12345678
            },
            "Huma-windows-x64-setup.exe": {
                "url": format!("{base}/Huma-windows-x64-setup.exe"),
                "size": 12345678
            }
        },
        "recentReleases": [
            {
                "version": "0.3.2",
                "tag": "v0.3.2",
                "notesByLocale": {
                    "en": "### Bug Fixes\n- Fixed tray tooltip flicker",
                    "zh-CN": "### 问题修复\n- 修复托盘提示闪烁"
                }
            },
            {
                "version": "0.3.1",
                "tag": "v0.3.1",
                "notesByLocale": {
                    "en": "### Features\n- Added multi-version updater",
                    "zh-CN": "### 新功能\n- 新增多版本更新聚合"
                }
            }
        ]
    })
    .to_string();

    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut req_buf = [0u8; 2048];
            let _ = stream.read(&mut req_buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                manifest_body.len(),
                manifest_body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    std::env::set_var("HUMA_UPDATE_ALLOW_LOOPBACK", "1");
    std::env::set_var("HUMA_UPDATE_MANIFEST_URL", format!("{base}/latest.json"));

    let mgr = UpdaterManager::new(paths.clone(), None, "0.3.0".to_string());
    let observed_phases = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let phases_cb = observed_phases.clone();

    let result = mgr
        .check_for_updates(true, move |st| {
            phases_cb.lock().unwrap().push(st.phase);
        })
        .await
        .expect("check_for_updates");

    std::env::remove_var("HUMA_UPDATE_MANIFEST_URL");
    std::env::remove_var("HUMA_UPDATE_ALLOW_LOOPBACK");
    let _ = server.await;

    let phases = observed_phases.lock().unwrap().clone();
    assert_eq!(phases, vec![UpdatePhase::Checking, UpdatePhase::Available]);
    assert_eq!(result.phase, UpdatePhase::Available);
    assert_eq!(result.latest_version.as_deref(), Some("0.3.2"));
    assert_eq!(result.stacked_count, 2);
    assert_eq!(result.first_new_version.as_deref(), Some("v0.3.1"));
    assert_eq!(result.aggregated_sections.len(), 2);
    assert_eq!(result.asset_size_bytes, Some(12345678));
}

#[test]
fn config_update_persists_idle_interval_injects_close_to_tray_and_handles_pre_init() {
    let (_tmp, paths) = setup_temp_huma_home();

    // P2 #4: Pre-init desktop-only pref patch succeeds without NOT_INITIALIZED
    let pre_res = update_config(
        &paths,
        &ConfigPatch {
            close_to_tray: Some(false),
            ..Default::default()
        },
    )
    .expect("desktop-only patch before init should succeed");
    assert_eq!(pre_res.get("closeToTray").and_then(Value::as_bool), Some(false));
    assert!(!load_desktop_prefs(&paths).close_to_tray);

    // Pre-init core config patch still returns NOT_INITIALIZED
    let pre_err = update_config(
        &paths,
        &ConfigPatch {
            idle_seconds: Some(90),
            ..Default::default()
        },
    )
    .expect_err("core config patch before init must fail");
    assert_eq!(pre_err.code, "NOT_INITIALIZED");

    // Initialize config.json and verify P0 #2 persistence & closeToTray injection
    write_sample_config(&paths);
    let loaded_before = load_config(&paths).expect("load_config");
    assert_eq!(
        loaded_before.get("closeToTray").and_then(Value::as_bool),
        Some(false)
    );

    let updated = update_config(
        &paths,
        &ConfigPatch {
            idle_seconds: Some(90),
            interval_seconds: Some(15),
            close_to_tray: Some(true),
            ..Default::default()
        },
    )
    .expect("update_config");
    assert_eq!(updated.get("idleSeconds").and_then(Value::as_u64), Some(90));
    assert_eq!(updated.get("intervalSeconds").and_then(Value::as_u64), Some(15));
    assert_eq!(updated.get("closeToTray").and_then(Value::as_bool), Some(true));

    // Reloading returns persisted values and keeps closeToTray out of config.json on disk
    let reloaded = load_config(&paths).expect("reload config");
    assert_eq!(reloaded.get("idleSeconds").and_then(Value::as_u64), Some(90));
    assert_eq!(reloaded.get("intervalSeconds").and_then(Value::as_u64), Some(15));
    assert_eq!(reloaded.get("closeToTray").and_then(Value::as_bool), Some(true));
    let raw_disk: Value =
        serde_json::from_str(&fs::read_to_string(&paths.config_path).unwrap()).unwrap();
    assert!(raw_disk.get("closeToTray").is_none());
    assert_eq!(raw_disk.get("idleSeconds").and_then(Value::as_u64), Some(90));
    assert_eq!(raw_disk.get("intervalSeconds").and_then(Value::as_u64), Some(15));

    // Reject zero intervalSeconds
    let zero_err = update_config(
        &paths,
        &ConfigPatch {
            interval_seconds: Some(0),
            ..Default::default()
        },
    )
    .expect_err("zero intervalSeconds must fail");
    assert_eq!(zero_err.code, "INVALID_INPUT");
}

#[tokio::test]
async fn updater_download_early_error_transitions_to_error_instead_of_wedging() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let _env_guard = UPDATER_ENV_LOCK.lock().await;
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://127.0.0.1:{}", addr.port());

    // Manifest intentionally omits platform assets so download_and_stage hits early `?` MISSING_ARCH_ASSET
    let manifest_body = json!({
        "schemaVersion": 1,
        "version": "0.3.5",
        "tag": "v0.3.5",
        "name": "Huma v0.3.5",
        "checksumsFile": "SHA256SUMS",
        "assets": {}
    })
    .to_string();

    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut req_buf = [0u8; 2048];
            let _ = stream.read(&mut req_buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                manifest_body.len(),
                manifest_body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    std::env::set_var("HUMA_UPDATE_ALLOW_LOOPBACK", "1");
    std::env::set_var("HUMA_UPDATE_MANIFEST_URL", format!("{base}/latest.json"));

    let mgr = UpdaterManager::new(paths.clone(), None, "0.3.0".to_string());
    mgr.force_can_self_update_for_test().await;
    mgr.check_for_updates(true, |_| {})
        .await
        .expect("check_for_updates");

    let dl_err = mgr
        .download_and_stage(|_| {})
        .await
        .expect_err("missing platform asset must fail");

    std::env::remove_var("HUMA_UPDATE_MANIFEST_URL");
    std::env::remove_var("HUMA_UPDATE_ALLOW_LOOPBACK");
    let _ = server.await;

    assert_eq!(dl_err.code, "MISSING_ARCH_ASSET");
    let final_state = mgr.get_state().await;
    assert_eq!(
        final_state.phase,
        UpdatePhase::Error,
        "updater must transition to Error instead of wedging in Downloading"
    );
    assert!(final_state.error.is_some());
}

#[test]
fn option_injection_and_reveal_canonicalization_guards() {
    assert!(validate_remote_name("-origin").is_err());
    assert!(validate_remote_name("--upload-pack=id").is_err());
    assert!(validate_remote_name("origin_1-a.b").is_ok());

    assert!(validate_safe_segment("-evil", "sessionSlug").is_err());
    assert!(validate_safe_segment("ok-slug", "sessionSlug").is_ok());

    assert!(validate_cli_value("--to-flag", "to").is_err());
    assert!(validate_cli_value("codex", "to").is_ok());

    assert!(normalize_remote_url_for_provider("git-remote", "--upload-pack=id").is_err());
    assert!(normalize_remote_url_for_provider("local-folder", "-evil-dir").is_err());
    let git_remote_err =
        normalize_remote_url_for_provider("git-remote", "https://github.com/org/repo.git")
            .expect_err("git-remote must be rejected as cloud upload remote");
    assert_eq!(git_remote_err.code, "INVALID_INPUT");
    assert!(
        git_remote_err.message.contains("Git repositories are not supported"),
        "unexpected error: {}",
        git_remote_err.message
    );
    assert!(
        normalize_remote_url_for_provider("local-folder", "https://github.com/org/repo.git")
            .is_err()
    );
    assert!(normalize_remote_url_for_provider("local-folder", "git@github.com:org/repo.git").is_err());
    assert!(normalize_remote_url_for_provider("local-folder", "ssh://git@example.com/repo.git").is_err());
    assert!(normalize_remote_url_for_provider("unknown", "https://github.com/org/repo.git").is_err());

    let (tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);
    let canonical = canonicalize_reveal_target(&tmp.path().to_string_lossy()).expect("canonical");
    assert!(canonical.is_absolute());
    assert!(!canonical.to_string_lossy().starts_with('-'));

    // upsert_remote_sync rejects new `git-remote`, allows `local-folder`, and `list_remotes_sync`
    // still gracefully lists any legacy `git` remote already present in config.json.
    let upsert_git_err = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "gh-backup".to_string(),
            mode: "add".to_string(),
            provider: "git-remote".to_string(),
            url: "git@github.com:org/huma.git".to_string(),
            ..Default::default()
        },
    )
    .expect_err("upsert git-remote must be rejected");
    assert_eq!(upsert_git_err.code, "INVALID_INPUT");

    let local_dir = tmp.path().join("local-sync-folder");
    let local_remote = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "local-drive".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: local_dir.to_string_lossy().into_owned(),
            ..Default::default()
        },
    )
    .expect("local-folder remote must still succeed");
    assert_eq!(local_remote.kind, "local");
    assert_eq!(local_remote.provider_hint, "local-folder");

    // Seed a legacy git remote directly in config.json and verify list_remotes_sync handles it gracefully
    let mut cfg = load_config(&paths).unwrap();
    cfg["remotes"]["legacy-git"] = json!({
        "url": "git@github.com:org/legacy.git",
        "kind": "git",
        "updatedAt": "2026-12-01T00:00:00Z"
    });
    write_json_atomic(&paths.config_path, &cfg, 0o644).unwrap();
    let listed = list_remotes_sync(&paths).expect("list remotes with legacy git");
    let legacy = listed
        .remotes
        .iter()
        .find(|r| r.name == "legacy-git")
        .expect("legacy git remote still listed for removal");
    assert_eq!(legacy.kind, "git");
    assert_eq!(legacy.provider_hint, "git-remote");
}

#[tokio::test]
async fn updater_rejects_non_canonical_github_redirect_and_fixes_empty_assets_checksum_url() {
    use reqwest::header::HeaderMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // 1. Canonical GitHub redirect check rejects redirect to non-GitHub host even with allow_loopback=true
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let redirect_url = Url::parse(&format!("http://127.0.0.1:{}/SHA256SUMS", addr.port())).unwrap();

    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf).await;
            let resp = "HTTP/1.1 302 Found\r\nLocation: https://evil.example.com/SHA256SUMS\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    let client = build_updater_http_client(None).expect("http client");
    let err = send_safe_get(
        &client,
        redirect_url,
        &HeaderMap::new(),
        "SHA256SUMS",
        true,
        true,
    )
    .await
    .expect_err("redirect to non-canonical host must be rejected");
    let _ = server.await;
    assert_eq!(err.code, "UNTRUSTED_HOST");

    // 2. Empty assets + *.githubusercontent.com manifest_source_url constructs canonical github.com SHA256SUMS URL
    let signed_source = Url::parse(
        "https://release-assets.githubusercontent.com/github-production-release-asset-123/latest.json?jwt=secret",
    )
    .unwrap();
    let raw = serde_json::to_vec(&json!({
        "schemaVersion": 1,
        "version": "0.3.2",
        "tag": "v0.3.2",
        "checksumsFile": "SHA256SUMS",
        "assets": {}
    }))
    .unwrap();
    let parsed = parse_latest_manifest_json(&raw, "langchou/huma", &signed_source, false)
        .expect("parse empty-assets manifest");
    let checksum_asset = parsed
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS")
        .expect("SHA256SUMS synthesized");
    assert_eq!(
        checksum_asset.download_url,
        "https://github.com/langchou/huma/releases/download/v0.3.2/SHA256SUMS"
    );
}

#[test]
fn windows_tasklist_csv_exact_pid_match_and_linux_relaunch_script() {
    let sample = "\"huma.exe\",\"1234\",\"Console\",\"1\",\"123 K\"\r\n\"node.exe\",\"567\",\"Console\",\"1\",\"45,123 K\"\r\n";
    assert!(parse_windows_tasklist_csv_contains_pid(sample, 1234));
    assert!(parse_windows_tasklist_csv_contains_pid(sample, 567));
    assert!(!parse_windows_tasklist_csv_contains_pid(sample, 123));
    assert!(!parse_windows_tasklist_csv_contains_pid(
        "INFO: No tasks are running which match the specified criteria.\r\n",
        1234
    ));

    let script = build_linux_appimage_relaunch_script();
    assert!(script.contains("kill -0 \"$pid\""));
    assert!(script.contains("exec \"$app\""));
}

#[tokio::test]
async fn local_folder_remote_stores_v2_local_kind_without_git_bare_pollution() {
    let (tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);
    let non_empty_dir = tmp.path().join("existing-files");
    fs::create_dir_all(&non_empty_dir).unwrap();
    fs::write(non_empty_dir.join("notes.txt"), "do not pollute").unwrap();

    let created = upsert_remote(
        &paths,
        UpsertRemoteParams {
            name: "local-backup".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: non_empty_dir.to_string_lossy().into_owned(),
            init_local_bare_repo: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect("v2 local-folder remote uses LocalObjectStore without git init --bare");

    assert_eq!(created.kind, "local");
    assert_eq!(created.provider_hint, "local-folder");
    assert!(!non_empty_dir.join("HEAD").exists());
    assert!(!non_empty_dir.join(".git").exists());
    assert_eq!(
        fs::read_to_string(non_empty_dir.join("notes.txt")).unwrap(),
        "do not pollute"
    );
}

// ---------------------------------------------------------------------------
// 8. macOS/Cross-Platform Permissions, Onboarding Gate & Info.plist Compliance
// ---------------------------------------------------------------------------

#[test]
fn desktop_prefs_backward_compat_onboarding_defaults_false_and_gates_daemon() {
    let (_tmp, paths) = setup_temp_huma_home();

    // Missing desktop-prefs.json -> onboarding_completed defaults to false
    let fresh = load_desktop_prefs(&paths);
    assert!(!fresh.onboarding_completed);
    assert!(fresh.close_to_tray);
    assert!(!fresh.daemon_user_stopped);
    assert!(!should_auto_start_daemon(&fresh, true));

    // Legacy desktop-prefs.json without `onboardingCompleted` key -> defaults false
    write_json_atomic(
        &paths.desktop_prefs_path,
        &json!({
            "closeToTray": false,
            "daemonUserStopped": false,
            "languageFallback": "zh-CN"
        }),
        0o644,
    )
    .expect("write legacy prefs");

    let legacy = load_desktop_prefs(&paths);
    assert!(!legacy.onboarding_completed);
    assert!(!legacy.close_to_tray);
    assert!(!legacy.daemon_user_stopped);
    assert_eq!(legacy.language_fallback.as_deref(), Some("zh-CN"));

    // Daemon startup gate requires onboarding_completed && initialized && !daemon_user_stopped
    assert!(!should_auto_start_daemon(&legacy, true));
    assert!(!should_auto_start_daemon(
        &DesktopPrefs {
            onboarding_completed: true,
            daemon_user_stopped: false,
            ..Default::default()
        },
        false,
    ));
    assert!(!should_auto_start_daemon(
        &DesktopPrefs {
            onboarding_completed: true,
            daemon_user_stopped: true,
            ..Default::default()
        },
        true,
    ));
    assert!(should_auto_start_daemon(
        &DesktopPrefs {
            onboarding_completed: true,
            daemon_user_stopped: false,
            ..Default::default()
        },
        true,
    ));
}

#[test]
fn complete_and_reset_onboarding_persistence_respects_daemon_opt_out() {
    let (_tmp, paths) = setup_temp_huma_home();

    // Seed existing desktop prefs that must be preserved
    save_desktop_prefs(
        &paths,
        &DesktopPrefs {
            close_to_tray: false,
            daemon_user_stopped: false,
            language_fallback: Some("en".to_string()),
            onboarding_completed: false,
        },
    )
    .expect("seed prefs");

    // User opts OUT of background daemon during onboarding
    let opted_out = persist_onboarding_completed(&paths, false).expect("complete onboarding");
    assert!(opted_out.onboarding_completed);
    assert!(opted_out.daemon_user_stopped);
    assert!(!opted_out.close_to_tray);
    assert_eq!(opted_out.language_fallback.as_deref(), Some("en"));
    assert!(!should_auto_start_daemon(&opted_out, true));

    // Verify exact camelCase JSON keys on disk
    let raw_disk: Value =
        serde_json::from_str(&fs::read_to_string(&paths.desktop_prefs_path).unwrap()).unwrap();
    assert_eq!(raw_disk["onboardingCompleted"], true);
    assert_eq!(raw_disk["daemonUserStopped"], true);
    assert_eq!(raw_disk["closeToTray"], false);

    // User re-completes onboarding opting IN to background daemon
    let opted_in = persist_onboarding_completed(&paths, true).expect("complete with daemon");
    assert!(opted_in.onboarding_completed);
    assert!(!opted_in.daemon_user_stopped);
    assert!(should_auto_start_daemon(&opted_in, true));

    // Resetting onboarding flips only onboarding_completed back to false
    let reset = persist_onboarding_reset(&paths).expect("reset onboarding");
    assert!(!reset.onboarding_completed);
    assert!(!reset.daemon_user_stopped);
    assert!(!reset.close_to_tray);
    assert_eq!(reset.language_fallback.as_deref(), Some("en"));
    assert!(!should_auto_start_daemon(&reset, true));
}

#[test]
fn permission_pane_strict_allowlist_and_url_mapping() {
    assert_eq!(
        serde_json::from_str::<PermissionPane>("\"fullDiskAccess\"").unwrap(),
        PermissionPane::FullDiskAccess
    );
    assert_eq!(
        serde_json::from_str::<PermissionPane>("\"loginItems\"").unwrap(),
        PermissionPane::LoginItems
    );
    assert_eq!(
        serde_json::from_str::<PermissionPane>("\"privacySecurity\"").unwrap(),
        PermissionPane::PrivacySecurity
    );

    assert_eq!(
        PermissionPane::FullDiskAccess.macos_settings_url(),
        "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"
    );
    assert_eq!(
        PermissionPane::LoginItems.macos_settings_url(),
        "x-apple.systempreferences:com.apple.LoginItems-Settings.extension"
    );
    assert_eq!(
        PermissionPane::PrivacySecurity.macos_settings_url(),
        "x-apple.systempreferences:com.apple.preference.security?Privacy"
    );

    assert_eq!(PermissionPane::FullDiskAccess.as_str(), "fullDiskAccess");
    assert_eq!(PermissionPane::LoginItems.as_str(), "loginItems");
    assert_eq!(PermissionPane::PrivacySecurity.as_str(), "privacySecurity");

    // Arbitrary URLs or unknown pane identifiers MUST be rejected at deserialization
    assert!(serde_json::from_str::<PermissionPane>("\"https://evil.example.com\"").is_err());
    assert!(serde_json::from_str::<PermissionPane>(
        "\"x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility\""
    )
    .is_err());
    assert!(serde_json::from_str::<PermissionPane>("\"accessibility\"").is_err());
    assert!(serde_json::from_str::<PermissionPane>("\"\"").is_err());
}

#[test]
fn silent_fda_probe_handles_granted_not_found_fallback_and_denied() {
    let tmp = TempDir::new().unwrap();
    let fake_home = tmp.path().join("home");

    // Verify canonical macOS probe paths never touch TCC-prompting user folders
    let macos_probes = macos_fda_probe_paths(&fake_home);
    assert_eq!(
        macos_probes[0],
        std::path::PathBuf::from("/Library/Application Support/com.apple.TCC/TCC.db")
    );
    for probe in &macos_probes {
        assert!(
            !is_protected_macos_folder(probe, &fake_home),
            "FDA probe path {} must never touch TCC-popup folders",
            probe.display()
        );
    }

    // All missing -> NotGranted safely
    let missing1 = tmp.path().join("missing1.db");
    let missing2 = tmp.path().join("missing2.db");
    assert_eq!(
        probe_fda_paths(&[missing1.clone(), missing2.clone()]),
        PermissionGrantState::NotGranted
    );

    // Missing first candidate falls back to readable second candidate -> Granted
    let readable = tmp.path().join("readable.db");
    fs::write(&readable, b"sqlite-placeholder").unwrap();
    assert_eq!(
        probe_fda_paths(&[missing1.clone(), readable.clone()]),
        PermissionGrantState::Granted
    );

    // PermissionDenied on first candidate -> NotGranted immediately (non-root Unix)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid()` is always safe to call.
        if unsafe { libc::geteuid() } != 0 {
            let denied = tmp.path().join("denied.db");
            fs::write(&denied, b"locked").unwrap();
            fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).unwrap();
            let state = probe_fda_paths(&[denied.clone(), readable.clone()]);
            let _ = fs::set_permissions(&denied, fs::Permissions::from_mode(0o600));
            assert_eq!(state, PermissionGrantState::NotGranted);
        }
    }
}

#[test]
fn safe_directory_audit_classifies_statuses_and_skips_protected_macos_folders() {
    let tmp = TempDir::new().unwrap();
    let fake_home = tmp.path().join("home");
    fs::create_dir_all(fake_home.join(".huma")).unwrap();
    fs::create_dir_all(fake_home.join(".claude")).unwrap();
    fs::create_dir_all(fake_home.join("Desktop")).unwrap();
    fs::create_dir_all(fake_home.join("Documents/secret")).unwrap();
    fs::create_dir_all(fake_home.join("Downloads")).unwrap();
    fs::create_dir_all(fake_home.join("Library/Mobile Documents/com~apple~CloudDocs")).unwrap();

    // Protected folder lexical detector catches direct, nested, case-insensitive, and traversal paths
    assert!(is_protected_macos_folder(&fake_home.join("Desktop"), &fake_home));
    assert!(is_protected_macos_folder(&fake_home.join("DESKTOP/sub"), &fake_home));
    assert!(is_protected_macos_folder(&fake_home.join("Documents/secret"), &fake_home));
    assert!(is_protected_macos_folder(&fake_home.join("Downloads/archive"), &fake_home));
    assert!(is_protected_macos_folder(
        &fake_home.join("Library/Mobile Documents/com~apple~CloudDocs"),
        &fake_home
    ));
    assert!(is_protected_macos_folder(
        &fake_home.join("Documents/../.huma"),
        &fake_home
    ));
    assert!(is_protected_macos_folder(
        &fake_home.join(".huma/../Desktop"),
        &fake_home
    ));
    assert!(!is_protected_macos_folder(&fake_home.join(".huma"), &fake_home));
    assert!(!is_protected_macos_folder(&fake_home.join(".claude"), &fake_home));

    // Explicit protected candidates passed into audit_directories_safe MUST be strictly skipped
    let mixed = vec![
        ("huma", "Huma Home", fake_home.join(".huma")),
        ("desktop", "Desktop", fake_home.join("Desktop")),
        ("docs", "Documents", fake_home.join("Documents/secret")),
        ("downloads", "Downloads", fake_home.join("Downloads")),
        (
            "icloud",
            "iCloud",
            fake_home.join("Library/Mobile Documents/com~apple~CloudDocs"),
        ),
        ("claude", "Claude Code", fake_home.join(".claude")),
        ("codex", "Codex CLI", fake_home.join(".codex")),
    ];
    let audited = audit_directories_safe(&mixed, &fake_home);
    let ids: Vec<&str> = audited.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, vec!["huma", "claude", "codex"]);
    assert_eq!(audited[0].status, "readable");
    assert_eq!(audited[1].status, "readable");
    assert_eq!(audited[2].status, "not_found");

    // If HUMA_HOME itself points under Documents (or via symlink to Documents), it MUST be skipped
    let docs_huma = HumaPaths::from_home(fake_home.join("Documents/huma-in-docs"));
    let agent_entries = audit_agent_directories_in_home(&docs_huma, &fake_home, &fake_home);
    assert!(
        !agent_entries.iter().any(|e| e.id == "huma"),
        "huma home inside ~/Documents must be skipped"
    );
    assert_eq!(
        agent_entries
            .iter()
            .find(|e| e.id == "claude-code")
            .map(|e| e.status.as_str()),
        Some("readable")
    );
    assert!(
        agent_entries.iter().find(|e| e.id == "codex").is_none(),
        "non-existent agent directories should be omitted to keep 34-agent audit clean"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // Symlink inside $HOME pointing to ~/Documents/secret MUST be skipped without following it
        let symlink_dot = fake_home.join(".kimi");
        std::os::unix::fs::symlink(fake_home.join("Documents/secret"), &symlink_dot).unwrap();
        let sym_audit = audit_directories_safe(
            &[("kimi", "Kimi CLI", symlink_dot.clone())],
            &fake_home,
        );
        assert!(sym_audit.is_empty(), "symlink targeting ~/Documents must be skipped");

        // P1 #5: 2-hop symlink chain (.hop_entry -> .hop_mid -> Documents/secret) MUST be blocked!
        let hop_mid = fake_home.join(".hop_mid");
        let hop_entry = fake_home.join(".hop_entry");
        std::os::unix::fs::symlink(fake_home.join("Documents/secret"), &hop_mid).unwrap();
        std::os::unix::fs::symlink(&hop_mid, &hop_entry).unwrap();
        assert!(
            is_protected_or_symlink_to_protected(&hop_entry, &fake_home),
            "2-hop symlink chain targeting ~/Documents must be rejected"
        );
        let two_hop_audit = audit_directories_safe(
            &[("twohop", "Two Hop", hop_entry.clone())],
            &fake_home,
        );
        assert!(two_hop_audit.is_empty(), "2-hop symlink chain must be skipped");

        // P1 #5: Relative 2-hop symlink chain MUST also be blocked!
        let rel_mid = fake_home.join(".rel_mid");
        let rel_entry = fake_home.join(".rel_entry");
        std::os::unix::fs::symlink("Documents/secret", &rel_mid).unwrap();
        std::os::unix::fs::symlink(".rel_mid", &rel_entry).unwrap();
        assert!(
            is_protected_or_symlink_to_protected(&rel_entry, &fake_home),
            "relative 2-hop symlink chain targeting ~/Documents must be rejected"
        );

        // P1 #5: Ancestor symlink (~/link_dir/sub where ~/link_dir -> ~/Documents) MUST be blocked!
        let ancestor_link = fake_home.join("link_dir");
        std::os::unix::fs::symlink(fake_home.join("Documents"), &ancestor_link).unwrap();
        let ancestor_child = ancestor_link.join("secret");
        assert!(
            is_protected_or_symlink_to_protected(&ancestor_child, &fake_home),
            "ancestor symlink targeting ~/Documents must be rejected"
        );
        let ancestor_audit = audit_directories_safe(
            &[("anc", "Ancestor Link", ancestor_child)],
            &fake_home,
        );
        assert!(ancestor_audit.is_empty(), "ancestor symlink path must be skipped");

        // P1 #5: Symlink loop MUST fail-closed (return true / skipped)!
        let loop_a = fake_home.join(".loop_a");
        let loop_b = fake_home.join(".loop_b");
        std::os::unix::fs::symlink(&loop_b, &loop_a).unwrap();
        std::os::unix::fs::symlink(&loop_a, &loop_b).unwrap();
        assert!(
            is_protected_or_symlink_to_protected(&loop_a, &fake_home),
            "symlink loop must fail closed"
        );

        // Safe symlink pointing to a non-protected directory MUST still be audited normally
        let safe_target = fake_home.join("custom_safe_agent");
        let safe_link = fake_home.join(".zcode");
        fs::create_dir_all(&safe_target).unwrap();
        std::os::unix::fs::symlink(&safe_target, &safe_link).unwrap();
        assert!(!is_protected_or_symlink_to_protected(&safe_link, &fake_home));
        let safe_audit = audit_directories_safe(
            &[("zcode", "ZCode", safe_link)],
            &fake_home,
        );
        assert_eq!(safe_audit.len(), 1);
        assert_eq!(safe_audit[0].status, "readable");

        // Unreadable dot-directory reports "permission_denied" (non-root Unix)
        // SAFETY: `geteuid()` is always safe to call.
        if unsafe { libc::geteuid() } != 0 {
            let locked = fake_home.join(".pi");
            fs::create_dir_all(&locked).unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
            let locked_audit =
                audit_directories_safe(&[("pi", "Pi Coding Agent", locked.clone())], &fake_home);
            let _ = fs::set_permissions(&locked, fs::Permissions::from_mode(0o700));
            assert_eq!(locked_audit.len(), 1);
            assert_eq!(locked_audit[0].status, "permission_denied");
        }
    }

    // Verify PermissionsStatusReport camelCase serialization & zero auxiliary permissions
    let huma_paths = HumaPaths::from_home(fake_home.join(".huma"));
    let report = build_permissions_status_report(&huma_paths, "macos", false);
    assert!(report.requested_auxiliary_permissions.is_empty());
    let serialized = serde_json::to_value(&report).unwrap();
    assert_eq!(serialized["platform"], "macos");
    assert_eq!(serialized["onboardingCompleted"], false);
    assert_eq!(serialized["loginItemEnabled"], false);
    assert_eq!(serialized["requestedAuxiliaryPermissions"], json!([]));
}

#[test]
fn macos_info_plist_contains_only_least_privilege_folder_usage_descriptions() {
    let plist_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Info.plist");
    assert!(
        plist_path.is_file(),
        "apps/desktop/src-tauri/Info.plist must exist"
    );

    let parsed = plist::Value::from_file(&plist_path).expect("Info.plist must be valid XML plist");
    let dict = parsed
        .as_dictionary()
        .expect("Info.plist root must be a <dict>");

    let required_keys = [
        "NSDesktopFolderUsageDescription",
        "NSDocumentsFolderUsageDescription",
        "NSDownloadsFolderUsageDescription",
        "NSRemovableVolumesUsageDescription",
    ];
    for key in required_keys {
        let desc = dict
            .get(key)
            .and_then(plist::Value::as_string)
            .unwrap_or_else(|| panic!("Info.plist missing string key {key}"));
        assert!(
            !desc.trim().is_empty(),
            "Info.plist key {key} must have a non-empty usage description"
        );
    }

    // Must NOT include high-privilege / unrelated privacy usage keys
    let forbidden_keys = [
        "NSAppleEventsUsageDescription",
        "NSCameraUsageDescription",
        "NSMicrophoneUsageDescription",
        "NSScreenCaptureUsageDescription",
        "NSContactsUsageDescription",
        "NSCalendarsUsageDescription",
        "NSLocationUsageDescription",
        "NSBluetoothAlwaysUsageDescription",
        "NSLocalNetworkUsageDescription",
    ];
    for key in forbidden_keys {
        assert!(
            !dict.contains_key(key),
            "Info.plist MUST NOT contain forbidden privacy key {key}"
        );
    }

    assert_eq!(
        dict.len(),
        required_keys.len(),
        "Info.plist should declare ONLY the 4 least-privilege folder usage descriptions"
    );
}

// ---------------------------------------------------------------------------
// 9. Remote Quota Policy Validation, Persistence, CLI Args & JSON Contract
// ---------------------------------------------------------------------------

#[test]
fn set_remote_quota_validates_bounds_persists_atomically_and_round_trips_in_list_remotes() {
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    // Initially origin has no quota configured
    let initial_remotes = list_remotes_sync(&paths).expect("list remotes before quota");
    assert_eq!(initial_remotes.remotes.len(), 1);
    assert!(initial_remotes.remotes[0].quota.is_none());

    // Setting preset = "r2-free" resolves default safe cap (9.5 GB) and rotate defaults
    let r2_free = set_remote_quota_sync(
        &paths,
        "origin",
        &RemoteQuotaPolicy {
            preset: Some("r2-free".to_string()),
            ..Default::default()
        },
    )
    .expect("set r2-free quota");
    assert_eq!(r2_free.preset.as_deref(), Some("r2-free"));
    assert_eq!(r2_free.max_bytes, Some(CLOUDFLARE_R2_SAFE_CAP_BYTES));
    assert_eq!(r2_free.warn_percent, Some(80));
    assert_eq!(r2_free.on_exceed.as_deref(), Some("rotate"));
    let r2_rot = r2_free.rotate.as_ref().expect("r2-free rotate defaults");
    assert_eq!(r2_rot.compact_bundles, Some(true));
    assert_eq!(r2_rot.keep_recent_bundles, Some(2));
    assert_eq!(r2_rot.prune_orphan_blobs, Some(true));
    assert_eq!(r2_rot.evict_oldest_blobs, Some(false));
    assert_eq!(r2_rot.target_percent, Some(80));

    // list_remotes_sync round-trips quota and config.json preserves unknown keys & remote fields
    let listed = list_remotes_sync(&paths).expect("list remotes with quota");
    assert_eq!(listed.remotes[0].quota.as_ref(), Some(&r2_free));
    let disk_cfg: Value =
        serde_json::from_str(&fs::read_to_string(&paths.config_path).unwrap()).unwrap();
    assert_eq!(disk_cfg["unknownTopLevelObject"]["nestedKey"], 42);
    assert_eq!(disk_cfg["remotes"]["origin"]["url"], "r2://my-bucket/huma");
    assert_eq!(
        disk_cfg["remotes"]["origin"]["quota"]["maxBytes"],
        CLOUDFLARE_R2_SAFE_CAP_BYTES
    );

    // Custom policy accepts null optional fields from JS and omits them on disk
    let js_policy: RemoteQuotaPolicy = serde_json::from_value(json!({
        "preset": "custom",
        "maxBytes": 4_000_000_000u64,
        "warnPercent": 85,
        "onExceed": "block",
        "rotate": {
            "compactBundles": true,
            "keepRecentBundles": 5,
            "pruneOrphanBlobs": true,
            "evictOldestBlobs": true,
            "maxAgeDays": null,
            "targetPercent": 75
        }
    }))
    .expect("deserialize JS quota policy with null maxAgeDays");
    let custom_saved = set_remote_quota_sync(&paths, "origin", &js_policy).expect("set custom");
    assert_eq!(custom_saved.max_bytes, Some(4_000_000_000));
    assert_eq!(custom_saved.on_exceed.as_deref(), Some("block"));
    let disk_custom: Value =
        serde_json::from_str(&fs::read_to_string(&paths.config_path).unwrap()).unwrap();
    assert!(disk_custom["remotes"]["origin"]["quota"]["rotate"]
        .get("maxAgeDays")
        .is_none());

    // Unlimited preset clears maxBytes cleanly
    let unlimited = set_remote_quota_sync(
        &paths,
        "origin",
        &RemoteQuotaPolicy {
            preset: Some("unlimited".to_string()),
            max_bytes: Some(1_000_000),
            on_exceed: Some("warn".to_string()),
            ..Default::default()
        },
    )
    .expect("set unlimited");
    assert!(unlimited.max_bytes.is_none());

    // Remote name & unknown remote guards
    assert_eq!(
        set_remote_quota_sync(&paths, "-evil", &RemoteQuotaPolicy::default())
            .unwrap_err()
            .code,
        "INVALID_INPUT"
    );
    assert_eq!(
        set_remote_quota_sync(&paths, "does-not-exist", &RemoteQuotaPolicy::default())
            .unwrap_err()
            .code,
        "NOT_FOUND"
    );

    // Policy bounds validation
    let invalid_cases = vec![
        RemoteQuotaPolicy {
            preset: Some("invalid-preset".to_string()),
            ..Default::default()
        },
        RemoteQuotaPolicy {
            max_bytes: Some(0),
            ..Default::default()
        },
        RemoteQuotaPolicy {
            warn_percent: Some(9),
            ..Default::default()
        },
        RemoteQuotaPolicy {
            warn_percent: Some(100),
            ..Default::default()
        },
        RemoteQuotaPolicy {
            on_exceed: Some("explode".to_string()),
            ..Default::default()
        },
        RemoteQuotaPolicy {
            rotate: Some(RemoteRotatePolicy {
                keep_recent_bundles: Some(0),
                ..Default::default()
            }),
            ..Default::default()
        },
        RemoteQuotaPolicy {
            rotate: Some(RemoteRotatePolicy {
                keep_recent_bundles: Some(51),
                ..Default::default()
            }),
            ..Default::default()
        },
        RemoteQuotaPolicy {
            rotate: Some(RemoteRotatePolicy {
                target_percent: Some(19),
                ..Default::default()
            }),
            ..Default::default()
        },
        RemoteQuotaPolicy {
            rotate: Some(RemoteRotatePolicy {
                target_percent: Some(96),
                ..Default::default()
            }),
            ..Default::default()
        },
        RemoteQuotaPolicy {
            rotate: Some(RemoteRotatePolicy {
                max_age_days: Some(0),
                ..Default::default()
            }),
            ..Default::default()
        },
        RemoteQuotaPolicy {
            rotate: Some(RemoteRotatePolicy {
                max_age_days: Some(3651),
                ..Default::default()
            }),
            ..Default::default()
        },
    ];
    for bad in invalid_cases {
        let err = validate_and_normalize_quota_policy(&bad)
            .expect_err("invalid quota policy must be rejected");
        assert_eq!(err.code, "INVALID_INPUT");
    }
}

#[test]
fn remote_quota_and_rotate_json_contract_round_trip() {
    // P1 #1: Backward-compatible float -> rounded u64 deserialization on warnPercent / targetPercent
    let float_policy: RemoteQuotaPolicy = serde_json::from_value(json!({
        "preset": "custom",
        "maxBytes": 5_000_000_000u64,
        "warnPercent": 85.6,
        "onExceed": "rotate",
        "rotate": {
            "targetPercent": 74.4
        }
    }))
    .expect("float warnPercent & targetPercent deserialize cleanly");
    assert_eq!(float_policy.warn_percent, Some(86));
    assert_eq!(float_policy.rotate.as_ref().unwrap().target_percent, Some(74));
    assert!(serde_json::from_value::<RemoteQuotaPolicy>(json!({ "warnPercent": -5.0 })).is_err());

    // Exact shared JSON contract round-trip for RemoteQuotaReport & RemoteRotateResult
    let report_json = json!({
        "remoteName": "origin",
        "remoteUrl": "r2://my-bucket/huma",
        "kind": "s3",
        "supported": true,
        "measuredAt": "2026-12-03T10:00:00.000Z",
        "manifestGeneration": 7,
        "totalUsedBytes": 142_600_000u64,
        "bundlesBytes": 42_000_000u64,
        "bundleCount": 4,
        "activeBundlesBytes": 30_000_000u64,
        "supersededBundlesBytes": 12_000_000u64,
        "supersededBundleCount": 2,
        "blobsBytes": 100_500_000u64,
        "blobCount": 12,
        "referencedBlobsBytes": 90_000_000u64,
        "orphanBlobsBytes": 10_500_000u64,
        "orphanBlobCount": 3,
        "manifestBytes": 100_000u64,
        "reclaimableBytes": 22_500_000u64,
        "activeRefCount": 2,
        "oldestBlobAt": "2026-11-01T00:00:00.000Z",
        "newestBundleAt": "2026-12-03T09:59:00.000Z",
        "freeTier": {
            "provider": "cloudflare-r2",
            "storageLimitBytes": 10_000_000_000u64,
            "safeRecommendedCapBytes": 9_500_000_000u64,
            "classALimitMonthly": 1_000_000u64,
            "classBLimitMonthly": 10_000_000u64,
            "usagePercent": 1.426
        },
        "policy": {
            "preset": "r2-free",
            "maxBytes": 9_500_000_000u64,
            "warnPercent": 80,
            "onExceed": "rotate"
        },
        "capUsagePercent": 1.501,
        "overWarning": false,
        "overCap": false,
        "unfetchedRefs": ["refs/heads/device/linux/main"]
    });
    let report: RemoteQuotaReport =
        serde_json::from_value(report_json.clone()).expect("parse RemoteQuotaReport");
    assert_eq!(report.manifest_generation, 7);
    assert_eq!(report.unfetched_refs, vec!["refs/heads/device/linux/main"]);
    let reserialized_report = serde_json::to_value(&report).unwrap();
    assert_eq!(reserialized_report["manifestGeneration"], 7);
    assert_eq!(
        reserialized_report["unfetchedRefs"],
        json!(["refs/heads/device/linux/main"])
    );
    assert_eq!(reserialized_report["freeTier"]["classALimitMonthly"], 1_000_000);
    assert_eq!(reserialized_report["freeTier"]["classBLimitMonthly"], 10_000_000);
    assert_eq!(reserialized_report["reclaimableBytes"], 22_500_000);
    assert_eq!(reserialized_report["overCap"], false);

    let rotate_json = json!({
        "remoteName": "origin",
        "dryRun": true,
        "beforeBytes": 142_600_000u64,
        "afterBytes": 120_100_000u64,
        "freedBytes": 22_500_000u64,
        "compactedBundleKey": "bundles/compact-001.bundle",
        "bundlesRemoved": 2,
        "bundlesFreedBytes": 12_000_000u64,
        "orphanBlobsRemoved": 3,
        "orphanBlobsFreedBytes": 10_500_000u64,
        "evictedBlobsRemoved": 0,
        "evictedBlobsFreedBytes": 0,
        "skippedUnfetchedRefs": ["refs/heads/device/linux/main"],
        "quotaAfter": report_json
    });
    let rotate: RemoteRotateResult =
        serde_json::from_value(rotate_json).expect("parse RemoteRotateResult");
    let reserialized_rotate = serde_json::to_value(&rotate).unwrap();
    assert_eq!(reserialized_rotate["freedBytes"], 22_500_000);
    assert_eq!(
        reserialized_rotate["skippedUnfetchedRefs"],
        json!(["refs/heads/device/linux/main"])
    );
    assert_eq!(reserialized_rotate["quotaAfter"]["remoteName"], "origin");
}

#[test]
fn onboarding_harness_overrides_and_tray_sync_gating() {
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    // P1 #4: apply_harness_overrides atomically persists disabled flags in config.json
    let mut overrides = HashMap::new();
    overrides.insert("codex".to_string(), false);
    overrides.insert("claude-code".to_string(), true);
    let updated = apply_harness_overrides(&paths, &overrides).expect("apply overrides");
    assert_eq!(updated["harnesses"]["codex"]["enabled"], false);
    assert_eq!(updated["harnesses"]["claude-code"]["enabled"], true);

    let disk_cfg: Value =
        serde_json::from_str(&fs::read_to_string(&paths.config_path).unwrap()).unwrap();
    assert_eq!(disk_cfg["harnesses"]["codex"]["enabled"], false);
    assert_eq!(disk_cfg["harnesses"]["claude-code"]["enabled"], true);
    assert_eq!(disk_cfg["unknownTopLevelObject"]["nestedKey"], 42);

    // Unknown harness must be rejected
    let mut bad = HashMap::new();
    bad.insert("not-a-harness".to_string(), false);
    assert_eq!(
        apply_harness_overrides(&paths, &bad).unwrap_err().code,
        "INVALID_INPUT"
    );

    // P2 #1: System tray Sync Now is gated strictly on onboarding_completed && initialized
    let default_prefs = DesktopPrefs::default();
    assert!(!is_tray_sync_enabled(&default_prefs, false));
    assert!(!is_tray_sync_enabled(&default_prefs, true));
    let completed = DesktopPrefs {
        onboarding_completed: true,
        ..DesktopPrefs::default()
    };
    assert!(!is_tray_sync_enabled(&completed, false));
    assert!(is_tray_sync_enabled(&completed, true));
}

// ---------------------------------------------------------------------------
// 10. Child Process CWD, Proxy Propagation, ANSI Stripping & 34-Agent Parity
// ---------------------------------------------------------------------------

#[test]
fn strip_ansi_escapes_removes_csi_osc_and_sanitizes_ipc_errors() {
    let wrangler_err = "\x1b[31m✗ \x1b[41;31m[ERROR]\x1b[0m Missing file or directory: /.wrangler/cache\n\x1b[38;5;245mDetails:\x1b[0m \x1b]8;;https://developers.cloudflare.com\x07Docs\x1b]8;;\x07";
    assert_eq!(
        strip_ansi_escapes(wrangler_err),
        "✗ [ERROR] Missing file or directory: /.wrangler/cache\nDetails: Docs"
    );

    // Private-mode CSI, 8-bit CSI, ST-terminated OSC, and CJK UTF-8 preservation
    let mixed = "\x1b[?25l\x1b[2K\x1b]0;Huma\x1b\\\u{009b}1;33m警告：网络不可达\x1b[0m\x1b[?25h";
    assert_eq!(strip_ansi_escapes(mixed), "警告：网络不可达");

    // Plain ASCII / UTF-8 passes through unchanged
    let plain = "All 34 agents synced cleanly (0 errors).";
    assert_eq!(strip_ansi_escapes(plain), plain);

    // IpcError constructors automatically sanitize both message and detail
    let err = IpcError::cli(
        "\x1b[31mwrangler failed\x1b[0m",
        "\x1b[31m✗ \x1b[41;31m[ERROR]\x1b[0m /.wrangler/cache",
    );
    assert_eq!(err.message, "wrangler failed");
    assert_eq!(err.detail.as_deref(), Some("✗ [ERROR] /.wrangler/cache"));
    assert!(!err.message.contains('\x1b'));
    assert!(!err.detail.as_deref().unwrap_or("").contains("[31m"));
}

#[test]
fn macos_scutil_proxy_parser_and_proxy_url_sanitization() {
    // 1. macOS `scutil --proxy` parser: HTTPS > HTTP > SOCKS5
    let scutil_clash = r#"<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
    1 : localhost
  }
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7891
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSPort : 7892
  SOCKSProxy : 127.0.0.1
}"#;
    assert_eq!(
        parse_macos_scutil_proxy(scutil_clash).as_deref(),
        Some("http://127.0.0.1:7891")
    );

    let scutil_socks_only = r#"<dictionary> {
  HTTPEnable : 0
  HTTPSEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 1080
  SOCKSProxy : 127.0.0.1
}"#;
    assert_eq!(
        parse_macos_scutil_proxy(scutil_socks_only).as_deref(),
        Some("socks5h://127.0.0.1:1080")
    );

    let scutil_disabled = "<dictionary> {\n  HTTPEnable : 0\n  HTTPSEnable : 0\n  SOCKSEnable : 0\n}";
    assert_eq!(parse_macos_scutil_proxy(scutil_disabled), None);

    // 2. Strict proxy URL sanitization: reject NUL, CR/LF, control chars, whitespace, disallowed schemes
    for bad in [
        "http://127.0.0.1:7890\0evil",
        "http://127.0.0.1:7890\r\nX-Injected: 1",
        "http://127.0.0.1:7890\n",
        "http://127.0.0.1:7890 extra",
        "file:///etc/passwd",
        "ftp://127.0.0.1:21",
        "javascript:alert(1)",
        "not-a-url",
    ] {
        assert_eq!(
            crate::updater::sanitize_proxy_url(bad),
            None,
            "malformed proxy URL must be rejected: {bad:?}"
        );
    }

    // 3. IPv6 bare host bracketing and strict validation when scutil host contains "://"
    let scutil_ipv6 = r#"<dictionary> {
  HTTPSEnable : 1
  HTTPSPort : 7891
  HTTPSProxy : ::1
}"#;
    assert_eq!(
        parse_macos_scutil_proxy(scutil_ipv6).as_deref(),
        Some("http://[::1]:7891")
    );
    let scutil_bad_scheme = r#"<dictionary> {
  HTTPSEnable : 1
  HTTPSPort : 7891
  HTTPSProxy : file:///etc/passwd
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : http://127.0.0.1:7890
}"#;
    assert_eq!(
        parse_macos_scutil_proxy(scutil_bad_scheme).as_deref(),
        Some("http://127.0.0.1:7890")
    );
    let scutil_nul = "<dictionary> {\n  HTTPSEnable : 1\n  HTTPSPort : 7891\n  HTTPSProxy : http://127.0.0.1:7891\0bad\n}";
    assert_eq!(parse_macos_scutil_proxy(scutil_nul), None);
}

#[test]
fn gemini_cli_non_false_positive_detection_and_accurate_triggers() {
    let (tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);
    let fake_home = tmp.path().join("home");

    // Antigravity + ~/.gemini/settings.json + empty ~/.gemini/tmp MUST NOT trigger gemini-cli!
    fs::create_dir_all(fake_home.join(".gemini/antigravity/brain")).unwrap();
    fs::create_dir_all(fake_home.join(".gemini/tmp/some-project-without-chats")).unwrap();
    fs::write(fake_home.join(".gemini/settings.json"), "{}").unwrap();

    let detected_antigravity_only = detect_harnesses_in_home(&paths, &fake_home);
    let ag = detected_antigravity_only
        .harnesses
        .iter()
        .find(|h| h.harness == "antigravity")
        .unwrap();
    let gemini = detected_antigravity_only
        .harnesses
        .iter()
        .find(|h| h.harness == "gemini-cli")
        .unwrap();
    assert!(ag.detected, "antigravity should be detected");
    assert!(
        !gemini.detected,
        "gemini-cli MUST NOT false-positive from ~/.gemini/settings.json or empty ~/.gemini/tmp"
    );

    // Permissions audit must also NOT report gemini-cli when no chats/ dir exists
    let audited_before = audit_agent_directories_in_home(&paths, &fake_home, &fake_home);
    assert!(audited_before.iter().any(|e| e.id == "antigravity"));
    assert!(!audited_before.iter().any(|e| e.id == "gemini-cli"));

    // Case A: Adding ~/.gemini/tmp/<proj>/chats/ triggers gemini-cli cleanly
    fs::create_dir_all(fake_home.join(".gemini/tmp/project-abc/chats")).unwrap();
    let detected_with_chats = detect_harnesses_in_home(&paths, &fake_home);
    let gemini_chats = detected_with_chats
        .harnesses
        .iter()
        .find(|h| h.harness == "gemini-cli")
        .unwrap();
    assert!(gemini_chats.detected);
    assert!(std::path::Path::new(
        gemini_chats.data_dir.as_deref().unwrap_or("")
    )
    .ends_with(std::path::Path::new(".gemini").join("tmp")));

    let audited_after = audit_agent_directories_in_home(&paths, &fake_home, &fake_home);
    assert_eq!(
        audited_after
            .iter()
            .find(|e| e.id == "gemini-cli")
            .map(|e| e.status.as_str()),
        Some("readable")
    );

    // Case B: Empty home + executable `gemini` binary on PATH triggers gemini-cli
    let empty_home = tmp.path().join("empty-home");
    let custom_bin = tmp.path().join("custom-bin");
    fs::create_dir_all(&empty_home).unwrap();
    fs::create_dir_all(&custom_bin).unwrap();
    let gemini_bin = custom_bin.join("gemini");
    fs::write(&gemini_bin, "#!/bin/sh\necho gemini\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&gemini_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let ctx = HarnessProbeContext {
        base_home: &empty_home,
        probe_system_path: false,
        extra_path_dirs: std::slice::from_ref(&custom_bin),
        app_dirs: &[],
        read_env: false,
    };
    let detected_via_bin = detect_harnesses_with_context(&paths, &ctx);
    let gemini_bin_item = detected_via_bin
        .harnesses
        .iter()
        .find(|h| h.harness == "gemini-cli")
        .unwrap();
    assert!(
        gemini_bin_item.detected,
        "gemini-cli should be detected when executable `gemini` binary is on PATH"
    );
}

#[test]
fn huma_34_agent_catalog_coverage_and_anti_false_positive_rules() {
    let expected_34: &[&str] = &[
        "antigravity",
        "agy-cli",
        "claude-code",
        "claude-desktop",
        "codex",
        "gemini-cli",
        "kimi",
        "zcode",
        "pi",
        "pi-desktop",
        "omp",
        "stepcode",
        "raft",
        "cindy",
        "workbuddy",
        "workbuddy-ai",
        "codebuddy",
        "opencode",
        "cursor",
        "cline",
        "droid",
        "grok",
        "qoder",
        "qoder-cn",
        "dsh",
        "hermes",
        "devin",
        "minimax-code",
        "dim",
        "liveagent",
        "alma",
        "openmausbot",
        "catpaw",
        "t3code",
    ];

    assert_eq!(HARNESS_DETECTORS.len(), 34);
    assert_eq!(VALID_HARNESSES.len(), 35);
    assert!(VALID_HARNESSES.contains(&"manual"));

    // Verify exact 1:1 coverage with zero duplicates
    let mut seen = std::collections::HashSet::new();
    for spec in HARNESS_DETECTORS {
        assert!(seen.insert(spec.id), "duplicate detector id: {}", spec.id);
        assert!(
            VALID_HARNESSES.contains(&spec.id),
            "detector {} missing from VALID_HARNESSES",
            spec.id
        );
    }
    for slug in expected_34 {
        assert!(
            seen.contains(slug),
            "expected session-backed agent `{slug}` missing from HARNESS_DETECTORS"
        );
    }

    let (tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);
    let fake_home = tmp.path().join("home");
    let fake_bins = fake_home.join(".local/bin");
    let fake_apps = fake_home.join("Applications");
    fs::create_dir_all(&fake_bins).unwrap();
    fs::create_dir_all(&fake_apps).unwrap();

    // Anti-false-positive checks:
    // 1. Shared / sign-in-only directories MUST NOT trigger detection
    fs::create_dir_all(fake_home.join(".cursor")).unwrap(); // bare ~/.cursor without projects/chats/cli-config
    fs::create_dir_all(fake_home.join(".qoder")).unwrap(); // bare ~/.qoder
    fs::create_dir_all(fake_home.join(".qoder-cn")).unwrap(); // bare ~/.qoder-cn
    fs::create_dir_all(fake_home.join(".claude")).unwrap();
    fs::write(fake_home.join(".claude/.credentials.json"), "{}").unwrap(); // sign-in only
    fs::create_dir_all(fake_home.join(".codex")).unwrap();
    fs::write(fake_home.join(".codex/auth.json"), "{}").unwrap(); // sign-in only
    // Smallstep `step` binary MUST NOT trigger `stepcode`
    let step_bin = fake_bins.join("step");
    fs::write(&step_bin, "#!/bin/sh\necho smallstep\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&step_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let clean_check = detect_harnesses_in_home(&paths, &fake_home);
    assert_eq!(clean_check.harnesses.len(), 34);
    for id in [
        "cursor",
        "qoder",
        "qoder-cn",
        "claude-code",
        "codex",
        "stepcode",
        "workbuddy",
        "workbuddy-ai",
        "t3code",
    ] {
        let item = clean_check.harnesses.iter().find(|h| h.harness == id).unwrap();
        assert!(
            !item.detected,
            "agent `{id}` must NOT false-positive on shared/leftover files"
        );
    }

    // Now test accurate detection across dedicated dirs, .app bundles, and CLI binaries
    fs::create_dir_all(fake_home.join(".workbuddy-ai/projects")).unwrap();
    fs::create_dir_all(fake_home.join(".local/share/opencode")).unwrap();
    fs::write(fake_home.join(".local/share/opencode/opencode.db"), b"").unwrap();
    fs::create_dir_all(fake_apps.join("Cursor.app")).unwrap();
    fs::create_dir_all(fake_home.join(".qoder/projects")).unwrap();
    fs::create_dir_all(fake_home.join(".stepcode/agent/sessions")).unwrap();
    fs::create_dir_all(fake_home.join(".slock/agents")).unwrap();
    fs::create_dir_all(fake_home.join(".hermes")).unwrap();
    fs::create_dir_all(fake_home.join(".sankuai/CatPawAI")).unwrap();
    fs::create_dir_all(fake_home.join("Library/Application Support/Claude")).unwrap();
    fs::create_dir_all(fake_home.join("Library/Application Support/alma")).unwrap();
    fs::create_dir_all(fake_home.join(".t3/userdata")).unwrap();
    fs::write(fake_home.join(".t3/userdata/statev2.sqlite"), b"").unwrap();

    let detected = detect_harnesses_in_home(&paths, &fake_home);
    let is_detected = |id: &str| {
        detected
            .harnesses
            .iter()
            .find(|h| h.harness == id)
            .unwrap()
            .detected
    };
    assert!(is_detected("workbuddy-ai"));
    assert!(
        !is_detected("workbuddy"),
        "workbuddy-ai dir must not trigger workbuddy"
    );
    assert!(is_detected("opencode"));
    assert!(is_detected("cursor")); // via Cursor.app!
    assert!(is_detected("qoder"));
    assert!(!is_detected("qoder-cn"));
    assert!(is_detected("stepcode"));
    assert!(is_detected("raft"));
    assert!(is_detected("hermes"));
    assert!(is_detected("catpaw"));
    assert!(is_detected("claude-desktop"));
    assert!(is_detected("alma"));
    assert!(is_detected("t3code"));

    // Verify set_harness_enabled works for registered agents including t3code
    let toggled = set_harness_enabled(&paths, "opencode", false).expect("toggle opencode");
    assert_eq!(toggled["harnesses"]["opencode"]["enabled"], false);
    let toggled_catpaw = set_harness_enabled(&paths, "catpaw", true).expect("toggle catpaw");
    assert_eq!(toggled_catpaw["harnesses"]["catpaw"]["enabled"], true);
    let toggled_t3code = set_harness_enabled(&paths, "t3code", false).expect("toggle t3code");
    assert_eq!(toggled_t3code["harnesses"]["t3code"]["enabled"], false);

    // Verify permissions audit includes huma + existing agents cleanly (omitting non-existent ones)
    let audit = audit_agent_directories_in_home(&paths, &fake_home, &fake_home);
    let audit_ids: Vec<&str> = audit.iter().map(|e| e.id.as_str()).collect();
    assert!(audit_ids.contains(&"huma"));
    assert!(audit_ids.contains(&"opencode"));
    assert!(audit_ids.contains(&"workbuddy-ai"));
    assert!(audit_ids.contains(&"qoder"));
    assert!(audit_ids.contains(&"stepcode"));
    assert!(audit_ids.contains(&"raft"));
    assert!(audit_ids.contains(&"hermes"));
    assert!(audit_ids.contains(&"catpaw"));
    assert!(audit_ids.contains(&"claude-desktop"));
    assert!(audit_ids.contains(&"alma"));
    assert!(audit_ids.contains(&"t3code"));
    assert!(!audit_ids.contains(&"kimi"));
    assert!(!audit_ids.contains(&"workbuddy"));
    assert!(!audit_ids.contains(&"claude-code")); // sign-in-only .credentials.json skipped!
    assert!(!audit_ids.contains(&"codex")); // sign-in-only auth.json skipped!
}

#[test]
fn popover_position_macos_windows_hidpi_and_multimonitor() {
    assert_eq!(POPOVER_LOGICAL_WIDTH, 368.0);
    assert_eq!(POPOVER_LOGICAL_HEIGHT, 468.0);

    // 1. macOS top bar centered (1.0x) — FLUSH docking (`gap = 0`, `y == tray_y + tray_h`)
    // tray center x = 1100 + 14 = 1114; pop_w = 368 -> x = 1114 - 184 = 930
    // y = tray_y(0) + tray_h(24) + gap(0) = 24
    assert_eq!(
        compute_popover_position(
            1100.0, 0.0, 28.0, 24.0, 368.0, 468.0, 0.0, 0.0, 1440.0, 900.0, 1.0, true
        ),
        (930, 24)
    );

    // 2. macOS right-edge clamping (1.0x): max_x = 1440 - 368 - 8 = 1064, flush y = 24
    assert_eq!(
        compute_popover_position(
            1400.0, 0.0, 28.0, 24.0, 368.0, 468.0, 0.0, 0.0, 1440.0, 900.0, 1.0, true
        ),
        (1064, 24)
    );

    // 3. macOS left-edge clamping (1.0x): min_x = 0 + 8 = 8, flush y = 24
    assert_eq!(
        compute_popover_position(
            12.0, 0.0, 28.0, 24.0, 368.0, 468.0, 0.0, 0.0, 1440.0, 900.0, 1.0, true
        ),
        (8, 24)
    );

    // 4. Windows bottom taskbar (1.0x): tray in bottom half -> place ABOVE tray with 4pt gap
    // raw_x = 1750 + 16 - 184 = 1582 -> clamped to 1920 - 368 - 8 = 1544
    // raw_y = 1040 - 468 - 4 = 568 (within [8, 1080 - 468 - 8 = 604])
    assert_eq!(
        compute_popover_position(
            1750.0, 1040.0, 32.0, 40.0, 368.0, 468.0, 0.0, 0.0, 1920.0, 1080.0, 1.0, false
        ),
        (1544, 568)
    );

    // 5. Linux / non-macOS top bar (1.0x): tray in upper half -> place BELOW tray with 4pt gap
    // raw_x = 1200 + 14 - 184 = 1030; raw_y = 0 + 28 + 4 = 32
    assert_eq!(
        compute_popover_position(
            1200.0, 0.0, 28.0, 28.0, 368.0, 468.0, 0.0, 0.0, 1920.0, 1080.0, 1.0, false
        ),
        (1030, 32)
    );

    // 6. HiDPI 2.0x scale factor (macOS Retina): margin = 16, flush gap = 0
    // Centered: raw_x = 2200 + 28 - 368 = 1860, y = 0 + 48 + 0 = 48
    assert_eq!(
        compute_popover_position(
            2200.0, 0.0, 56.0, 48.0, 736.0, 936.0, 0.0, 0.0, 2880.0, 1800.0, 2.0, true
        ),
        (1860, 48)
    );
    // Right-edge clamp at 2.0x: max_x = 2880 - 736 - 16 = 2128, flush y = 48
    assert_eq!(
        compute_popover_position(
            2810.0, 0.0, 56.0, 48.0, 736.0, 936.0, 0.0, 0.0, 2880.0, 1800.0, 2.0, true
        ),
        (2128, 48)
    );
    // Left-edge clamp at 2.0x: min_x = 16, flush y = 48
    assert_eq!(
        compute_popover_position(
            10.0, 0.0, 56.0, 48.0, 736.0, 936.0, 0.0, 0.0, 2880.0, 1800.0, 2.0, true
        ),
        (16, 48)
    );

    // 7. Multi-monitor negative mon_x (secondary display left of primary), macOS flush
    // mon_x = -1920, mon_w = 1920 -> right edge = 0 -> max_x = 0 - 368 - 8 = -376, y = 24
    assert_eq!(
        compute_popover_position(
            -50.0, 0.0, 28.0, 24.0, 368.0, 468.0, -1920.0, 0.0, 1920.0, 1080.0, 1.0, true
        ),
        (-376, 24)
    );
    // Centered on negative-x monitor: raw_x = -960 + 14 - 184 = -1130, y = 24
    assert_eq!(
        compute_popover_position(
            -960.0, 0.0, 28.0, 24.0, 368.0, 468.0, -1920.0, 0.0, 1920.0, 1080.0, 1.0, true
        ),
        (-1130, 24)
    );

    // 8. Multi-monitor positive offset (mon_x = 2880, mon_y = 120), macOS flush
    // raw_x = 4600 + 14 - 184 = 4430, max_x = 2880 + 1920 - 368 - 8 = 4424 -> clamped to 4424
    // raw_y = 120 + 24 + 0 = 144 (flush against menu bar bottom on secondary monitor!)
    assert_eq!(
        compute_popover_position(
            4600.0, 120.0, 28.0, 24.0, 368.0, 468.0, 2880.0, 120.0, 1920.0, 1080.0, 1.0, true
        ),
        (4424, 144)
    );

    // 9. Defensive edge cases: invalid scale & tiny monitor must never panic
    // On macOS, min_y = mon_y (0) so tiny monitor clamps cleanly to (8, 0).
    assert_eq!(
        compute_popover_position(
            50.0, 0.0, 20.0, 20.0, 368.0, 468.0, 0.0, 0.0, 300.0, 400.0, 0.0, true
        ),
        (8, 0)
    );
    assert_eq!(
        compute_popover_position(
            1100.0, 0.0, 28.0, 24.0, 368.0, 468.0, 0.0, 0.0, 1440.0, 900.0, f64::NAN, true
        ),
        (930, 24)
    );
}

#[test]
fn popover_blur_debounce_suppression_boundaries() {
    // Never blurred (0 sentinel) -> allow opening
    assert!(!should_suppress_reopen_after_blur(0, 0));
    assert!(!should_suppress_reopen_after_blur(0, 100));

    // Immediately after blur -> suppress reopen
    assert!(should_suppress_reopen_after_blur(1_000, 1_000));
    assert!(should_suppress_reopen_after_blur(1_000, 1_120));
    assert!(should_suppress_reopen_after_blur(
        1_000,
        1_000 + POPOVER_BLUR_DEBOUNCE_MS - 1
    ));

    // Exact boundary and beyond -> allow reopen
    assert!(!should_suppress_reopen_after_blur(
        1_000,
        1_000 + POPOVER_BLUR_DEBOUNCE_MS
    ));
    assert!(!should_suppress_reopen_after_blur(1_000, 2_500));

    // Clock regression (now < last) -> fail open, never permanently lock out popover
    assert!(!should_suppress_reopen_after_blur(2_000, 1_900));
}

#[test]
fn navigate_event_serialization_preserves_backward_compat_and_harness() {
    let from_popover = NavigateEvent {
        view: "sessions".to_string(),
        tab: None,
        open_update_modal: None,
        harness: Some("claude-code".to_string()),
    };
    let val = serde_json::to_value(&from_popover).expect("serialize popover nav event");
    assert_eq!(val, json!({ "view": "sessions", "harness": "claude-code" }));

    let from_tray_update = NavigateEvent {
        view: "settings".to_string(),
        tab: Some("updates".to_string()),
        open_update_modal: Some(true),
        harness: None,
    };
    let val2 = serde_json::to_value(&from_tray_update).expect("serialize update nav event");
    assert_eq!(
        val2,
        json!({ "view": "settings", "tab": "updates", "openUpdateModal": true })
    );

    // Verify `build_navigate_event` supports `"agents"`, `tab`, and `open_update_modal`
    let agents_ev = build_navigate_event(Some(" agents ".to_string()), None, None, None)
        .expect("agents nav event");
    assert_eq!(agents_ev.view, "agents");
    assert_eq!(agents_ev.harness, None);
    assert_eq!(agents_ev.tab, None);
    assert_eq!(agents_ev.open_update_modal, None);

    let update_ev = build_navigate_event(
        Some("settings".to_string()),
        Some("  ".to_string()),
        Some(" updates ".to_string()),
        Some(true),
    )
    .expect("settings updates nav event");
    assert_eq!(
        serde_json::to_value(&update_ev).unwrap(),
        json!({ "view": "settings", "tab": "updates", "openUpdateModal": true })
    );

    assert_eq!(build_navigate_event(None, None, None, None), None);
    assert_eq!(
        build_navigate_event(Some("   ".to_string()), None, Some("updates".to_string()), None),
        None
    );

    // When `open_update_modal == Some(true)`, omitted view/tab default cleanly to settings/updates
    let modal_only_ev = build_navigate_event(None, None, None, Some(true))
        .expect("default settings updates nav event when openUpdateModal=true");
    assert_eq!(
        serde_json::to_value(&modal_only_ev).unwrap(),
        json!({ "view": "settings", "tab": "updates", "openUpdateModal": true })
    );
    let settings_no_tab_ev = build_navigate_event(Some("settings".to_string()), None, None, Some(true))
        .expect("settings default updates tab when openUpdateModal=true");
    assert_eq!(
        serde_json::to_value(&settings_no_tab_ev).unwrap(),
        json!({ "view": "settings", "tab": "updates", "openUpdateModal": true })
    );
}

#[test]
fn tray_update_menu_labels_and_modal_routing_cover_all_actionable_phases() {
    for phase in [
        UpdatePhase::Available,
        UpdatePhase::Downloading,
        UpdatePhase::Reconnecting,
        UpdatePhase::Verifying,
        UpdatePhase::Unpacking,
        UpdatePhase::ReadyToRestart,
        UpdatePhase::Error,
    ] {
        assert!(
            should_open_update_modal_on_tray_click(phase),
            "expected phase {phase:?} to open UpdateModal on tray click"
        );
    }
    for phase in [UpdatePhase::Idle, UpdatePhase::Checking, UpdatePhase::UpToDate] {
        assert!(
            !should_open_update_modal_on_tray_click(phase),
            "expected phase {phase:?} to run check instead of immediately opening UpdateModal"
        );
    }

    // Never double-prefix `vv` when version includes a leading `v`
    assert_eq!(
        format_tray_update_label(UpdatePhase::Available, Some("v2.3.2"), true),
        "新版本可用：v2.3.2…"
    );
    assert_eq!(
        format_tray_update_label(UpdatePhase::Available, Some("2.3.2"), false),
        "Update Available: v2.3.2…"
    );
    assert_eq!(
        format_tray_update_label(UpdatePhase::ReadyToRestart, Some("v2.3.2"), false),
        "Restart to Update to v2.3.2"
    );
    assert_eq!(
        format_tray_update_label(UpdatePhase::Downloading, Some("2.3.2"), true),
        "正在更新 v2.3.2…"
    );
    assert_eq!(
        format_tray_update_label(UpdatePhase::Error, Some("2.3.2"), false),
        "Update Failed — Retry…"
    );
    assert_eq!(
        format_tray_update_label(UpdatePhase::UpToDate, Some("2.3.1"), true),
        "检查更新…"
    );
}

#[test]
fn window_close_policy_prevents_zombie_popover_and_preserves_tray_hide() {
    // Popover hides on user close, allows close on explicit quit
    assert_eq!(
        decide_window_close_action(POPOVER_WINDOW_LABEL, true, false),
        WindowCloseAction::PreventAndHide
    );
    assert_eq!(
        decide_window_close_action(POPOVER_WINDOW_LABEL, false, false),
        WindowCloseAction::PreventAndHide
    );
    assert_eq!(
        decide_window_close_action(POPOVER_WINDOW_LABEL, false, true),
        WindowCloseAction::AllowClose
    );

    // Main window hides when close_to_tray is enabled, quits cleanly when disabled or explicit_quit
    assert_eq!(
        decide_window_close_action("main", true, false),
        WindowCloseAction::PreventAndHide
    );
    assert_eq!(
        decide_window_close_action("main", false, false),
        WindowCloseAction::QuitApp
    );
    assert_eq!(
        decide_window_close_action("main", true, true),
        WindowCloseAction::QuitApp
    );
}

#[test]
fn tray_rect_guard_rejects_zero_sized_rects_and_scales_logical_rects() {
    // Default / zero-sized rects fall through to corner fallback
    assert_eq!(
        extract_usable_tray_rect_physical(&tauri::Rect::default(), 2.0),
        None
    );
    let zero_phys = tauri::Rect {
        position: tauri::Position::Physical(tauri::PhysicalPosition::new(100, 0)),
        size: tauri::Size::Physical(tauri::PhysicalSize::new(0, 0)),
    };
    assert_eq!(extract_usable_tray_rect_physical(&zero_phys, 1.0), None);

    // Valid physical rect is preserved without double-scaling
    let valid_phys = tauri::Rect {
        position: tauri::Position::Physical(tauri::PhysicalPosition::new(2200, 0)),
        size: tauri::Size::Physical(tauri::PhysicalSize::new(56, 48)),
    };
    assert_eq!(
        extract_usable_tray_rect_physical(&valid_phys, 2.0),
        Some((2200.0, 0.0, 56.0, 48.0))
    );

    // Valid logical rect scales cleanly by monitor scale factor
    let valid_logical = tauri::Rect {
        position: tauri::Position::Logical(tauri::LogicalPosition::new(1100.0, 0.0)),
        size: tauri::Size::Logical(tauri::LogicalSize::new(28.0, 24.0)),
    };
    assert_eq!(
        extract_usable_tray_rect_physical(&valid_logical, 2.0),
        Some((2200.0, 0.0, 56.0, 48.0))
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_bundle_icon_cache_refresh_touches_bundle_and_runs_lsregister() {
    use crate::updater::{
        macos_swap_helper_script, refresh_macos_bundle_icon_cache_with_lsregister,
        MACOS_LSREGISTER_PATH,
    };
    use std::os::unix::fs::PermissionsExt;

    // 1. Detached macOS swap helper must touch the replaced bundle and call lsregister -f
    //    immediately after atomic swap and before relaunching via `open -n`.
    let script = macos_swap_helper_script();
    let swap_idx = script
        .find(r#"mv -- "$STAGED" "$TARGET""#)
        .expect("swap move in helper script");
    let touch_idx = script
        .find(r#"/usr/bin/touch -- "$TARGET""#)
        .expect("bundle touch in helper script");
    let lsreg_idx = script
        .find(MACOS_LSREGISTER_PATH)
        .expect("lsregister path in helper script");
    let lsreg_flag_idx = script
        .find(r#""$LSREGISTER" -f "$TARGET""#)
        .expect("lsregister -f invocation in helper script");
    let open_idx = script
        .rfind(r#"if [ "$NO_RELAUNCH" != "--no-relaunch" ]; then"#)
        .expect("relaunch block in helper script");
    assert!(swap_idx < touch_idx);
    assert!(touch_idx < lsreg_idx);
    assert!(lsreg_idx < lsreg_flag_idx);
    assert!(lsreg_flag_idx < open_idx);

    // 2. Rust helper updates bundle mtime and invokes lsregister -f <bundle> non-fatally.
    let tmp = TempDir::new().expect("tempdir");
    let app_bundle = tmp.path().join("Huma.app");
    fs::create_dir_all(app_bundle.join("Contents")).unwrap();

    // Set an older mtime via `touch -t` so we can verify mtime advances cleanly.
    let status = std::process::Command::new("/usr/bin/touch")
        .args(["-t", "202001010000", app_bundle.to_str().unwrap()])
        .status()
        .expect("backdate mtime");
    assert!(status.success());
    let before_mtime = fs::metadata(&app_bundle).unwrap().modified().unwrap();

    let log_file = tmp.path().join("lsregister-args.log");
    let fake_lsregister = tmp.path().join("fake-lsregister");
    fs::write(
        &fake_lsregister,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n", log_file.display()),
    )
    .unwrap();
    fs::set_permissions(&fake_lsregister, fs::Permissions::from_mode(0o755)).unwrap();

    refresh_macos_bundle_icon_cache_with_lsregister(&app_bundle, &fake_lsregister);

    let after_mtime = fs::metadata(&app_bundle).unwrap().modified().unwrap();
    assert!(
        after_mtime > before_mtime,
        "expected bundle mtime to advance after refresh"
    );
    let logged = fs::read_to_string(&log_file).expect("fake lsregister log");
    let lines: Vec<&str> = logged.lines().collect();
    assert_eq!(lines, vec!["-f", app_bundle.to_str().unwrap()]);

    // 3. Missing lsregister, non-existent path, and symlinks must be safely ignored (non-fatal).
    let missing_lsregister = tmp.path().join("does-not-exist");
    refresh_macos_bundle_icon_cache_with_lsregister(&app_bundle, &missing_lsregister);
    refresh_macos_bundle_icon_cache_with_lsregister(&tmp.path().join("NoSuch.app"), &fake_lsregister);

    let symlink_bundle = tmp.path().join("Symlink.app");
    std::os::unix::fs::symlink(&app_bundle, &symlink_bundle).unwrap();
    let sym_log = tmp.path().join("sym-lsregister.log");
    let sym_lsregister = tmp.path().join("sym-lsregister");
    fs::write(
        &sym_lsregister,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n", sym_log.display()),
    )
    .unwrap();
    fs::set_permissions(&sym_lsregister, fs::Permissions::from_mode(0o755)).unwrap();
    refresh_macos_bundle_icon_cache_with_lsregister(&symlink_bundle, &sym_lsregister);
    assert!(
        !sym_log.exists(),
        "symlink app bundle must be refused by icon cache refresh"
    );

    // 4. Fingerprint-gated startup icon refresh runs once on first boot, skips when unchanged,
    //    and triggers again if `Contents/Resources/icon.icns` bytes change.
    let contents_res = app_bundle.join("Contents").join("Resources");
    fs::create_dir_all(&contents_res).unwrap();
    fs::write(app_bundle.join("Contents").join("Info.plist"), "<plist/>").unwrap();
    fs::write(contents_res.join("icon.icns"), b"dark-icon-v1").unwrap();

    let marker_dir = tmp.path().join("huma-home");
    fs::create_dir_all(&marker_dir).unwrap();
    let marker = marker_dir.join(".macos-icon-fingerprint");
    let fp_log = tmp.path().join("fp-lsregister.log");
    let fp_lsregister = tmp.path().join("fp-lsregister");
    fs::write(
        &fp_lsregister,
        format!("#!/bin/sh\nprintf 'run\\n' >> \"{}\"\n", fp_log.display()),
    )
    .unwrap();
    fs::set_permissions(&fp_lsregister, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(
        crate::updater::ensure_macos_bundle_icon_cache_fresh_for_bundle(
            &app_bundle,
            &marker,
            &fp_lsregister
        ),
        "first boot should refresh icon cache and write fingerprint"
    );
    assert!(
        !crate::updater::ensure_macos_bundle_icon_cache_fresh_for_bundle(
            &app_bundle,
            &marker,
            &fp_lsregister
        ),
        "subsequent boot with identical icon.icns must skip refresh"
    );
    fs::write(contents_res.join("icon.icns"), b"white-bg-black-huma-v2").unwrap();
    assert!(
        crate::updater::ensure_macos_bundle_icon_cache_fresh_for_bundle(
            &app_bundle,
            &marker,
            &fp_lsregister
        ),
        "updated icon.icns must trigger a fresh LaunchServices registration"
    );
    let runs = fs::read_to_string(&fp_log).unwrap();
    assert_eq!(runs.lines().count(), 2);
}

// ---------------------------------------------------------------------------
// 11. Google Drive (gdrive://) Remotes, 0600 Credentials, Quota & OAuth Security
// ---------------------------------------------------------------------------

#[test]
fn gdrive_url_normalization_provider_hint_and_traversal_guards() {
    assert_eq!(infer_provider_hint("gdrive", "gdrive://HumaSync", None), "gdrive");
    assert_eq!(
        infer_provider_hint("gdrive", "gdrive://appDataFolder", None),
        "gdrive"
    );

    // Valid folder, nested folder, appDataFolder, and folder/<id> forms
    assert_eq!(
        normalize_remote_url_for_provider("gdrive", "HumaSync").unwrap(),
        "gdrive://HumaSync"
    );
    assert_eq!(
        normalize_remote_url_for_provider("gdrive", "  gdrive://HumaSync/  ").unwrap(),
        "gdrive://HumaSync"
    );
    assert_eq!(
        normalize_remote_url_for_provider("gdrive", "Backups/Huma/v2/").unwrap(),
        "gdrive://Backups/Huma/v2"
    );
    assert_eq!(
        normalize_remote_url_for_provider("gdrive", "gdrive://My Backups/Huma").unwrap(),
        "gdrive://My Backups/Huma"
    );
    assert_eq!(
        normalize_remote_url_for_provider("gdrive", "appDataFolder").unwrap(),
        "gdrive://appDataFolder"
    );
    assert_eq!(
        normalize_remote_url_for_provider("gdrive", "gdrive://appDataFolder/").unwrap(),
        "gdrive://appDataFolder"
    );
    assert_eq!(
        normalize_remote_url_for_provider("gdrive", "gdrive://appDataFolder/sub/").unwrap(),
        "gdrive://appDataFolder/sub"
    );
    assert_eq!(
        normalize_remote_url_for_provider("gdrive", "folder/1AbCdEfGh_123-xyz").unwrap(),
        "gdrive://folder/1AbCdEfGh_123-xyz"
    );
    assert_eq!(
        normalize_remote_url_for_provider("gdrive", "gdrive://folder/1AbCdEfGh_123-xyz/huma/")
            .unwrap(),
        "gdrive://folder/1AbCdEfGh_123-xyz/huma"
    );

    // Rejection of empty, traversal (.. / .), missing folder ID, wrong schemes, backslashes, control chars
    for bad in [
        "",
        "   ",
        "gdrive://",
        "gdrive:///",
        "gdrive://folder",
        "gdrive://folder/",
        "gdrive://folder/-bad-id",
        "gdrive://folder/bad id with space",
        "gdrive://folder/id?query=1",
        "gdrive://folder/id'quote",
        "gdrive://folder/中文id",
        "../secret",
        "gdrive://../secret",
        "gdrive://HumaSync/../other",
        "gdrive://HumaSync/..",
        "gdrive://HumaSync/.",
        "gdrive://HumaSync//nested",
        "gdrive://HumaSync\\nested",
        "https://drive.google.com/drive/folders/123",
        "-evil-flag",
        "HumaSync\n",
        "HumaSync\r",
        "HumaSync\0",
        "HumaSync\x07bell",
    ] {
        let err = normalize_remote_url_for_provider("gdrive", bad)
            .expect_err(&format!("expected invalid gdrive URL to fail: {bad:?}"));
        assert_eq!(err.code, "INVALID_INPUT", "bad gdrive URL: {bad:?}");
    }
}

#[test]
fn gdrive_upsert_remote_sync_stores_0600_creds_without_leakage_and_preserves_refresh_token() {
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    // 1. Add a Google Drive remote with OAuth tokens & E2EE passphrase
    let added = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "gdrive-main".to_string(),
            mode: "add".to_string(),
            provider: "gdrive".to_string(),
            url: "HumaSync/".to_string(),
            set_as_default: Some(true),
            client_id: Some("123456.apps.googleusercontent.com".to_string()),
            client_secret: Some("GOCSPX-super-secret-value".to_string()),
            refresh_token: Some("1//0g-REFRESH-TOKEN-SECRET".to_string()),
            access_token: Some("ya29.ACCESS-TOKEN-SECRET".to_string()),
            account_email: Some("alice@example.com".to_string()),
            root_folder_id: Some("1RootFolderIdXYZ".to_string()),
            encryption_passphrase: Some("e2ee-gdrive-passphrase".to_string()),
            ..Default::default()
        },
    )
    .expect("upsert_remote_sync add gdrive");

    assert_eq!(added.name, "gdrive-main");
    assert_eq!(added.kind, "gdrive");
    assert_eq!(added.provider_hint, "gdrive");
    assert_eq!(added.url, "gdrive://HumaSync");
    assert!(added.has_stored_credentials);
    assert!(added.has_encryption_passphrase);
    assert!(added.is_default);

    // 2. Verify strict 0600 permissions on credentials.json
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&paths.credentials_path)
            .expect("stat credentials.json")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "credentials.json MUST have strict 0600 mode");
    }

    // 3. Verify ZERO secret leakage into config.json or list_remotes_sync
    let config_raw = fs::read_to_string(&paths.config_path).expect("read config.json");
    let listed = list_remotes_sync(&paths).expect("list remotes");
    let listed_raw = serde_json::to_string(&listed).expect("serialize listed remotes");

    for secret in [
        "GOCSPX-super-secret-value",
        "1//0g-REFRESH-TOKEN-SECRET",
        "ya29.ACCESS-TOKEN-SECRET",
        "e2ee-gdrive-passphrase",
        "123456.apps.googleusercontent.com",
    ] {
        assert!(
            !config_raw.contains(secret),
            "config.json MUST NOT contain secret {secret}"
        );
        assert!(
            !listed_raw.contains(secret),
            "list_remotes_sync MUST NOT expose secret {secret}"
        );
    }

    // Unknown top-level fields in config.json MUST be preserved
    let cfg_val: Value = serde_json::from_str(&config_raw).unwrap();
    assert_eq!(cfg_val["unknownTopLevelObject"]["nestedKey"], 42);
    assert_eq!(cfg_val["remotes"]["gdrive-main"]["kind"], "gdrive");
    assert_eq!(cfg_val["remotes"]["gdrive-main"]["url"], "gdrive://HumaSync");

    // Seed accessTokenExpiresAt into credentials.json to verify preservation rules on edit
    let mut seeded = load_credentials(&paths).expect("load creds");
    if let Some(StoredRemoteCredential::Gdrive {
        access_token_expires_at,
        ..
    }) = seeded.remotes.get_mut("gdrive-main")
    {
        *access_token_expires_at = Some("2026-12-03T18:00:00.000Z".to_string());
    }
    save_credentials(&paths, &seeded).expect("save seeded creds");

    // Verify camelCase keys in credentials.json on disk
    let creds_disk: Value =
        serde_json::from_str(&fs::read_to_string(&paths.credentials_path).unwrap()).unwrap();
    let gdrive_disk = &creds_disk["remotes"]["gdrive-main"];
    assert_eq!(gdrive_disk["kind"], "gdrive");
    assert_eq!(gdrive_disk["clientId"], "123456.apps.googleusercontent.com");
    assert_eq!(gdrive_disk["clientSecret"], "GOCSPX-super-secret-value");
    assert_eq!(gdrive_disk["refreshToken"], "1//0g-REFRESH-TOKEN-SECRET");
    assert_eq!(gdrive_disk["accessToken"], "ya29.ACCESS-TOKEN-SECRET");
    assert_eq!(
        gdrive_disk["accessTokenExpiresAt"],
        "2026-12-03T18:00:00.000Z"
    );
    assert_eq!(gdrive_disk["accountEmail"], "alice@example.com");
    assert_eq!(gdrive_disk["rootFolderId"], "1RootFolderIdXYZ");

    // 4. Edit URL & passphrase WITHOUT re-entering OAuth secrets -> existing refresh_token & client_secret MUST be preserved!
    let edited_url_only = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "gdrive-main".to_string(),
            mode: "edit".to_string(),
            provider: "gdrive".to_string(),
            url: "gdrive://Backups/Huma".to_string(),
            encryption_passphrase: Some("updated-passphrase".to_string()),
            ..Default::default()
        },
    )
    .expect("edit gdrive URL only");
    assert_eq!(edited_url_only.url, "gdrive://Backups/Huma");
    assert!(edited_url_only.has_stored_credentials);
    assert!(edited_url_only.has_encryption_passphrase);

    let after_edit_creds = load_credentials(&paths).expect("reload creds after URL edit");
    match after_edit_creds.remotes.get("gdrive-main") {
        Some(StoredRemoteCredential::Gdrive {
            client_id,
            client_secret,
            refresh_token,
            access_token,
            access_token_expires_at,
            account_email,
            root_folder_id,
            ..
        }) => {
            assert_eq!(
                client_id.as_deref(),
                Some("123456.apps.googleusercontent.com")
            );
            assert_eq!(client_secret.as_deref(), Some("GOCSPX-super-secret-value"));
            assert_eq!(refresh_token.as_deref(), Some("1//0g-REFRESH-TOKEN-SECRET"));
            assert_eq!(access_token.as_deref(), Some("ya29.ACCESS-TOKEN-SECRET"));
            assert_eq!(
                access_token_expires_at.as_deref(),
                Some("2026-12-03T18:00:00.000Z")
            );
            assert_eq!(account_email.as_deref(), Some("alice@example.com"));
            assert_eq!(root_folder_id.as_deref(), Some("1RootFolderIdXYZ"));
        }
        other => panic!("expected preserved Gdrive credential, got {other:?}"),
    }

    // 5. Partial edit updating ONLY account_email merges cleanly and preserves refresh_token & expiry
    let _ = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "gdrive-main".to_string(),
            mode: "edit".to_string(),
            provider: "gdrive".to_string(),
            url: "gdrive://Backups/Huma".to_string(),
            account_email: Some("bob@example.com".to_string()),
            ..Default::default()
        },
    )
    .expect("edit gdrive email");
    let merged_creds = load_credentials(&paths).expect("reload merged creds");
    match merged_creds.remotes.get("gdrive-main") {
        Some(StoredRemoteCredential::Gdrive {
            client_secret,
            refresh_token,
            access_token_expires_at,
            account_email,
            ..
        }) => {
            assert_eq!(client_secret.as_deref(), Some("GOCSPX-super-secret-value"));
            assert_eq!(refresh_token.as_deref(), Some("1//0g-REFRESH-TOKEN-SECRET"));
            assert_eq!(
                access_token_expires_at.as_deref(),
                Some("2026-12-03T18:00:00.000Z")
            );
            assert_eq!(account_email.as_deref(), Some("bob@example.com"));
        }
        other => panic!("expected merged Gdrive credential, got {other:?}"),
    }

    // 5b. Replacing refresh_token WITHOUT providing a new access_token MUST clear stale access_token & expiry
    let _ = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "gdrive-main".to_string(),
            mode: "edit".to_string(),
            provider: "gdrive".to_string(),
            url: "gdrive://Backups/Huma".to_string(),
            refresh_token: Some("1//0g-NEW-REFRESH-TOKEN".to_string()),
            ..Default::default()
        },
    )
    .expect("replace gdrive refresh_token");
    let after_rt_creds = load_credentials(&paths).expect("reload creds after refresh_token update");
    match after_rt_creds.remotes.get("gdrive-main") {
        Some(StoredRemoteCredential::Gdrive {
            client_id,
            client_secret,
            refresh_token,
            access_token,
            access_token_expires_at,
            ..
        }) => {
            assert_eq!(
                client_id.as_deref(),
                Some("123456.apps.googleusercontent.com")
            );
            assert_eq!(client_secret.as_deref(), Some("GOCSPX-super-secret-value"));
            assert_eq!(refresh_token.as_deref(), Some("1//0g-NEW-REFRESH-TOKEN"));
            assert_eq!(
                access_token.as_deref(),
                None,
                "stale access_token MUST be cleared when refresh_token changes without explicit access_token"
            );
            assert_eq!(access_token_expires_at.as_deref(), None);
        }
        other => panic!("expected updated Gdrive credential, got {other:?}"),
    }

    // 5c. Switching client_id MUST clear mismatched client_secret, refresh_token, and access_token
    let _ = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "gdrive-main".to_string(),
            mode: "edit".to_string(),
            provider: "gdrive".to_string(),
            url: "gdrive://Backups/Huma".to_string(),
            client_id: Some("999999.apps.googleusercontent.com".to_string()),
            ..Default::default()
        },
    )
    .expect("switch gdrive client_id");
    let after_cid_creds = load_credentials(&paths).expect("reload creds after client_id switch");
    match after_cid_creds.remotes.get("gdrive-main") {
        Some(StoredRemoteCredential::Gdrive {
            client_id,
            client_secret,
            refresh_token,
            access_token,
            access_token_expires_at,
            ..
        }) => {
            assert_eq!(
                client_id.as_deref(),
                Some("999999.apps.googleusercontent.com")
            );
            assert_eq!(client_secret.as_deref(), None);
            assert_eq!(refresh_token.as_deref(), None);
            assert_eq!(access_token.as_deref(), None);
            assert_eq!(access_token_expires_at.as_deref(), None);
        }
        other => panic!("expected re-cliented Gdrive credential, got {other:?}"),
    }

    // 6. has_remote_credentials for gdrive requires non-empty refresh_token, access_token, or client_id (or encryption)
    let mut meta_only_creds = CredentialsFile::default();
    meta_only_creds.remotes.insert(
        "meta-only".to_string(),
        StoredRemoteCredential::Gdrive {
            client_id: Some("   ".to_string()),
            client_secret: None,
            refresh_token: None,
            access_token: None,
            access_token_expires_at: None,
            account_email: Some("only-email@example.com".to_string()),
            root_folder_id: Some("folder123".to_string()),
            encryption_passphrase: None,
        },
    );
    assert!(
        !has_remote_credentials(&meta_only_creds, "meta-only"),
        "gdrive entry without refresh_token/access_token/client_id must report false"
    );
    meta_only_creds.remotes.insert(
        "cid-only".to_string(),
        StoredRemoteCredential::Gdrive {
            client_id: Some("cid.apps.googleusercontent.com".to_string()),
            client_secret: None,
            refresh_token: None,
            access_token: None,
            access_token_expires_at: None,
            account_email: None,
            root_folder_id: None,
            encryption_passphrase: None,
        },
    );
    assert!(has_remote_credentials(&meta_only_creds, "cid-only"));
}

#[test]
fn gdrive_free_quota_preset_and_report_deserialization_without_r2_class_ops() {
    assert_eq!(GOOGLE_DRIVE_FREE_STORAGE_BYTES, 15_000_000_000);
    assert_eq!(GOOGLE_DRIVE_SAFE_CAP_BYTES, 14_000_000_000);

    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    // Add a gdrive remote and apply "gdrive-free" preset via set_remote_quota_sync
    let _ = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "gdrive".to_string(),
            mode: "add".to_string(),
            provider: "gdrive".to_string(),
            url: "gdrive://HumaSync".to_string(),
            ..Default::default()
        },
    )
    .expect("add gdrive remote");

    let policy = set_remote_quota_sync(
        &paths,
        "gdrive",
        &RemoteQuotaPolicy {
            preset: Some("gdrive-free".to_string()),
            ..Default::default()
        },
    )
    .expect("set gdrive-free quota");

    assert_eq!(policy.preset.as_deref(), Some("gdrive-free"));
    assert_eq!(policy.max_bytes, Some(GOOGLE_DRIVE_SAFE_CAP_BYTES));
    assert_eq!(policy.warn_percent, Some(80));
    assert_eq!(policy.on_exceed.as_deref(), Some("rotate"));
    let rot = policy.rotate.as_ref().expect("gdrive-free rotate defaults");
    assert_eq!(rot.compact_bundles, Some(true));
    assert_eq!(rot.keep_recent_bundles, Some(2));
    assert_eq!(rot.prune_orphan_blobs, Some(true));
    assert_eq!(rot.evict_oldest_blobs, Some(false));
    assert_eq!(rot.target_percent, Some(80));

    // Verify persistence and round-trip in list_remotes_sync
    let listed = list_remotes_sync(&paths).expect("list remotes");
    let gdrive_remote = listed
        .remotes
        .iter()
        .find(|r| r.name == "gdrive")
        .expect("gdrive remote listed");
    assert_eq!(gdrive_remote.quota.as_ref(), Some(&policy));

    // Deserialize a Google Drive RemoteQuotaReport JSON WITHOUT classALimitMonthly / classBLimitMonthly!
    let gdrive_report_json = json!({
        "remoteName": "gdrive",
        "remoteUrl": "gdrive://HumaSync",
        "kind": "gdrive",
        "supported": true,
        "measuredAt": "2026-12-03T14:00:00.000Z",
        "manifestGeneration": 3,
        "totalUsedBytes": 750_000_000u64,
        "bundlesBytes": 250_000_000u64,
        "bundleCount": 2,
        "activeBundlesBytes": 200_000_000u64,
        "supersededBundlesBytes": 50_000_000u64,
        "supersededBundleCount": 1,
        "blobsBytes": 499_900_000u64,
        "blobCount": 8,
        "referencedBlobsBytes": 450_000_000u64,
        "orphanBlobsBytes": 49_900_000u64,
        "orphanBlobCount": 1,
        "manifestBytes": 100_000u64,
        "reclaimableBytes": 99_900_000u64,
        "activeRefCount": 1,
        "freeTier": {
            "provider": "google-drive",
            "storageLimitBytes": GOOGLE_DRIVE_FREE_STORAGE_BYTES,
            "safeRecommendedCapBytes": GOOGLE_DRIVE_SAFE_CAP_BYTES,
            "usagePercent": 5.0
        },
        "policy": {
            "preset": "gdrive-free",
            "maxBytes": GOOGLE_DRIVE_SAFE_CAP_BYTES,
            "warnPercent": 80,
            "onExceed": "rotate"
        },
        "capUsagePercent": 5.36,
        "overWarning": false,
        "overCap": false,
        "unfetchedRefs": []
    });

    let report: RemoteQuotaReport = serde_json::from_value(gdrive_report_json)
        .expect("Google Drive RemoteQuotaReport without R2 Class A/B fields MUST deserialize");
    assert_eq!(report.kind, "gdrive");
    let free = report.free_tier.as_ref().expect("google-drive freeTier");
    assert_eq!(free.provider, "google-drive");
    assert_eq!(free.storage_limit_bytes, GOOGLE_DRIVE_FREE_STORAGE_BYTES);
    assert_eq!(free.safe_recommended_cap_bytes, GOOGLE_DRIVE_SAFE_CAP_BYTES);
    assert_eq!(free.class_a_limit_monthly, None);
    assert_eq!(free.class_b_limit_monthly, None);

    // Reserialized JSON omits absent classALimitMonthly / classBLimitMonthly
    let reserialized = serde_json::to_value(&report).unwrap();
    assert!(reserialized["freeTier"].get("classALimitMonthly").is_none());
    assert!(reserialized["freeTier"].get("classBLimitMonthly").is_none());

    // Deserialize a 30 TB paid Google Drive RemoteQuotaReport with live providerQuota fields
    let paid_30tb_json = json!({
        "remoteName": "gdrive-30tb",
        "remoteUrl": "rclone://huma-gdrive/HumaSync",
        "kind": "rclone",
        "supported": true,
        "measuredAt": "2026-12-03T14:05:00.000Z",
        "manifestGeneration": 4,
        "totalUsedBytes": 250_000_000u64,
        "freeTier": null,
        "providerTotalBytes": 30_000_000_000_000u64,
        "providerUsedBytes": 1_200_000_000_000u64,
        "providerFreeBytes": 28_800_000_000_000u64,
        "providerUnlimited": false,
        "providerQuota": {
            "provider": "google-drive",
            "totalBytes": 30_000_000_000_000u64,
            "usedBytes": 1_200_000_000_000u64,
            "freeBytes": 28_800_000_000_000u64,
            "unlimited": false,
            "source": "rclone-about"
        },
        "policy": {
            "preset": "custom",
            "maxBytes": 30_000_000_000_000u64,
            "warnPercent": 80,
            "onExceed": "rotate"
        },
        "capUsagePercent": 0.00083,
        "overWarning": false,
        "overCap": false,
        "unfetchedRefs": []
    });
    let paid_report: RemoteQuotaReport = serde_json::from_value(paid_30tb_json)
        .expect("30 TB Google Drive RemoteQuotaReport with providerQuota MUST deserialize");
    assert_eq!(paid_report.free_tier, None);
    assert_eq!(paid_report.provider_total_bytes, Some(30_000_000_000_000));
    assert_eq!(paid_report.provider_used_bytes, Some(1_200_000_000_000));
    assert_eq!(paid_report.provider_free_bytes, Some(28_800_000_000_000));
    assert_eq!(paid_report.provider_unlimited, Some(false));
    assert_eq!(
        paid_report.provider_quota.as_ref().and_then(|q| q.total_bytes),
        Some(30_000_000_000_000)
    );
    assert_eq!(paid_report.policy.max_bytes, Some(30_000_000_000_000));
}

// ---------------------------------------------------------------------------
// 11. Resource Profile Config, Zero-Form Google Drive Readiness & v2 Bundle Config
// ---------------------------------------------------------------------------

#[test]
fn resource_profile_config_validation_and_persistence() {
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    // Default when unset is "balanced"
    assert_eq!(read_resource_profile(&paths), "balanced");

    // Persist each valid profile (case-insensitive & trimmed)
    for (input, expected) in [("eco", "eco"), ("  FAST ", "fast"), ("Balanced", "balanced")] {
        let updated = update_config(
            &paths,
            &ConfigPatch {
                resource_profile: Some(input.to_string()),
                ..Default::default()
            },
        )
        .expect("update resourceProfile");
        assert_eq!(updated["resourceProfile"], expected);
        assert_eq!(read_resource_profile(&paths), expected);
        // Preserves existing keys
        assert_eq!(updated["deviceId"], "dev-mac-01");
    }

    // Invalid profile rejected with INVALID_INPUT without mutating stored value
    for bad in ["turbo", "", "  ", "realtime"] {
        let err = update_config(
            &paths,
            &ConfigPatch {
                resource_profile: Some(bad.to_string()),
                ..Default::default()
            },
        )
        .expect_err("invalid resourceProfile must be rejected");
        assert_eq!(err.code, "INVALID_INPUT");
        assert!(validate_resource_profile(bad).is_err());
    }
    assert_eq!(read_resource_profile(&paths), "balanced");
}

#[test]
fn rclone_gdrive_provider_hint_error_dedup_tool_readiness_and_v2_bundle_config() {
    // 1. infer_provider_hint recognizes rclone://huma-gdrive variants as "gdrive"
    assert_eq!(
        infer_provider_hint("rclone", "rclone://huma-gdrive", None),
        "gdrive"
    );
    assert_eq!(
        infer_provider_hint("rclone", "rclone://huma-gdrive/HumaSync", None),
        "gdrive"
    );
    assert_eq!(
        infer_provider_hint("rclone", "rclone://huma-gdrive:HumaSync", None),
        "gdrive"
    );
    assert_eq!(
        infer_provider_hint("rclone", "rclone://onedrive/HumaSync", None),
        "rclone"
    );
    assert_eq!(
        infer_provider_hint("rclone", "rclone://huma-gdrive-extra/HumaSync", None),
        "rclone"
    );

    // 2. build_configured_remote also promotes rclone remotes with gdrive-free quota preset to "gdrive"
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);
    let _ = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "gd-rclone".to_string(),
            mode: "add".to_string(),
            provider: "rclone".to_string(),
            url: "rclone://huma-gdrive/HumaSync".to_string(),
            ..Default::default()
        },
    )
    .expect("upsert huma-gdrive rclone remote");
    let _ = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "gd-quota-rclone".to_string(),
            mode: "add".to_string(),
            provider: "rclone".to_string(),
            url: "rclone://custom-drive/HumaSync".to_string(),
            quota: Some(RemoteQuotaPolicy {
                preset: Some("gdrive-free".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .expect("upsert gdrive-free quota rclone remote");

    let listed = list_remotes_sync(&paths).expect("list remotes");
    let r1 = listed.remotes.iter().find(|r| r.name == "gd-rclone").unwrap();
    assert_eq!(r1.kind, "rclone");
    assert_eq!(r1.provider_hint, "gdrive");
    let r2 = listed
        .remotes
        .iter()
        .find(|r| r.name == "gd-quota-rclone")
        .unwrap();
    assert_eq!(r2.kind, "rclone");
    assert_eq!(r2.provider_hint, "gdrive");

    // 3. Error deduplication in IpcError::with_detail
    let dup_direct = IpcError::with_detail("CLI_ERROR", "same error", "same error");
    assert_eq!(dup_direct.message, "same error");
    assert_eq!(dup_direct.detail, None);

    // 4. gdrive_oauth_ready readiness computation + compile-time option_env fallback
    assert_eq!(
        resolve_default_gdrive_client_id(Some("runtime-cid"), Some("compiled-cid")).as_deref(),
        Some("runtime-cid")
    );
    assert_eq!(
        resolve_default_gdrive_client_id(None, Some("compiled-cid")).as_deref(),
        Some("compiled-cid")
    );
    assert_eq!(
        resolve_default_gdrive_client_id(Some("   "), Some("  compiled-cid  ")).as_deref(),
        Some("compiled-cid")
    );
    assert_eq!(resolve_default_gdrive_client_id(None, Some("  ")), None);
    assert!(compute_gdrive_oauth_ready(true, None, None));
    assert!(compute_gdrive_oauth_ready(false, Some("cid-env"), None));
    assert!(compute_gdrive_oauth_ready(false, None, Some("cid-default")));
    assert!(!compute_gdrive_oauth_ready(false, None, None));
    assert!(!compute_gdrive_oauth_ready(false, Some("   "), Some("")));

    // 5. Verify tauri.conf.json: trafficLightPosition, preserved bundle ID/productName, NO bundled CLI resources
    let tauri_conf: Value = serde_json::from_str(include_str!("../tauri.conf.json"))
        .expect("parse tauri.conf.json");
    assert_eq!(tauri_conf["identifier"], "dev.huma.menubar");
    assert_eq!(tauri_conf["productName"], "Huma");
    assert_eq!(tauri_conf["version"], env!("CARGO_PKG_VERSION"));
    assert!(
        tauri_conf["bundle"].get("resources").is_none(),
        "ADR-3: tauri.conf.json MUST NOT bundle legacy Bun CLI resources"
    );
    let main_win = tauri_conf["app"]["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["label"] == "main")
        .expect("main window");
    assert_eq!(main_win["trafficLightPosition"]["x"], 16);
    assert_eq!(main_win["trafficLightPosition"]["y"], 20);
}

// ---------------------------------------------------------------------------
// 12. Desktop Self-Uninstall IPC, Path Safety Guards & Detached Helper
// ---------------------------------------------------------------------------

#[test]
fn uninstall_preview_lists_allowlisted_targets_computes_data_size_and_respects_options() {
    let tmp = TempDir::new().unwrap();
    let fake_home = tmp.path().join("fake-home");
    let huma_home = fake_home.join(".huma");
    let paths = HumaPaths::from_home(huma_home.clone());
    fs::create_dir_all(&paths.repo_dir).unwrap();
    fs::write(&paths.config_path, b"{\"deviceId\":\"d1\"}").unwrap(); // 17 bytes
    fs::write(paths.repo_dir.join("sample.txt"), b"0123456789").unwrap(); // 10 bytes

    // Seed allowlisted CLI binaries
    #[cfg(windows)]
    let bin_name = "huma.exe";
    #[cfg(not(windows))]
    let bin_name = "huma";
    fs::create_dir_all(huma_home.join("bin")).unwrap();
    fs::write(huma_home.join("bin").join(bin_name), b"bin1").unwrap(); // 4 bytes
    fs::create_dir_all(fake_home.join(".local").join("bin")).unwrap();
    fs::write(fake_home.join(".local").join("bin").join(bin_name), b"bin2").unwrap();

    // Seed fake app bundle & cache on macOS
    let fake_app = fake_home.join("Applications").join("Huma.app");
    let fake_exe = fake_app.join("Contents").join("MacOS").join("Huma");
    fs::create_dir_all(fake_exe.parent().unwrap()).unwrap();
    fs::write(&fake_exe, b"exe").unwrap();

    #[cfg(target_os = "macos")]
    {
        let agents = fake_home.join("Library").join("LaunchAgents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(agents.join("dev.huma.daemon.plist"), b"<plist/>").unwrap();
        let caches = fake_home
            .join("Library")
            .join("Caches")
            .join("dev.huma.menubar");
        fs::create_dir_all(&caches).unwrap();
    }

    // Default options: remove_cli = false, purge_data = false
    let preview_default = preview_uninstall_with_context(
        &paths,
        &fake_home,
        Some(&fake_exe),
        false,
        &UninstallOptions {
            remove_cli: false,
            purge_data: false,
        },
    )
    .expect("preview default uninstall");

    assert_eq!(preview_default.huma_home, huma_home.to_string_lossy());
    assert_eq!(preview_default.data_size_bytes, 17 + 10 + 4);
    assert_eq!(dir_size_bytes_safe(&huma_home), 31);
    assert!(preview_default.items.iter().any(|i| i.kind == "daemon"));
    assert!(!preview_default.items.iter().any(|i| i.kind == "cli"));
    assert!(!preview_default.items.iter().any(|i| i.kind == "data"));
    // Zero TCC paths ever appear in uninstall preview
    for item in &preview_default.items {
        let lower = item.path.to_ascii_lowercase();
        assert!(!lower.contains("/documents"));
        assert!(!lower.contains("/desktop"));
        assert!(!lower.contains("/downloads"));
        assert!(!lower.contains("mobile documents"));
    }

    #[cfg(target_os = "macos")]
    {
        assert_eq!(
            preview_default.app_bundle_path.as_deref(),
            Some(fake_app.to_string_lossy().as_ref())
        );
        assert!(preview_default
            .items
            .iter()
            .any(|i| i.kind == "app" && i.exists));
        assert!(preview_default
            .items
            .iter()
            .any(|i| i.kind == "autostart" && i.exists));
        assert!(preview_default
            .items
            .iter()
            .any(|i| i.kind == "cache" && i.exists));
    }

    // With remove_cli = true & purge_data = true
    let preview_full = preview_uninstall_with_context(
        &paths,
        &fake_home,
        Some(&fake_exe),
        false,
        &UninstallOptions {
            remove_cli: true,
            purge_data: true,
        },
    )
    .expect("preview full uninstall");
    assert_eq!(
        preview_full
            .items
            .iter()
            .filter(|i| i.kind == "cli" && i.exists)
            .count(),
        2
    );
    assert_eq!(
        preview_full
            .items
            .iter()
            .filter(|i| i.kind == "data" && i.exists)
            .count(),
        1
    );

    // Verify exact camelCase JSON contract shared with frontend
    let json_val = serde_json::to_value(&preview_full).unwrap();
    assert!(json_val.get("items").is_some());
    assert!(json_val.get("appBundlePath").is_some());
    assert!(json_val.get("humaHome").is_some());
    assert_eq!(json_val["dataSizeBytes"], 31);

    let opts: UninstallOptions =
        serde_json::from_value(json!({ "removeCli": true, "purgeData": false })).unwrap();
    assert!(opts.remove_cli);
    assert!(!opts.purge_data);

    let exec_val = serde_json::to_value(UninstallExecuteResponse {
        started: true,
        removed_immediately: vec!["/a".to_string()],
        scheduled_for_exit: vec!["/b".to_string()],
    })
    .unwrap();
    assert_eq!(exec_val["started"], true);
    assert_eq!(exec_val["removedImmediately"], json!(["/a"]));
    assert_eq!(exec_val["scheduledForExit"], json!(["/b"]));

    let roundtrip: UninstallPreviewResponse = serde_json::from_value(json_val).unwrap();
    assert_eq!(roundtrip.data_size_bytes, 31);
}

#[test]
fn uninstall_path_safety_guards_reject_roots_home_applications_tcc_and_non_huma_paths() {
    let tmp = TempDir::new().unwrap();
    let user_home = tmp.path().join("home-user");
    let huma_home = user_home.join(".huma");
    fs::create_dir_all(&huma_home).unwrap();

    // Forbidden roots, $HOME, ancestors, system dirs, containers, and TCC folders
    for bad in [
        std::path::PathBuf::from("/"),
        user_home.clone(),
        user_home.parent().unwrap().to_path_buf(),
        std::path::PathBuf::from("/Applications"),
        std::path::PathBuf::from("/Users"),
        std::path::PathBuf::from("/usr/local/bin"),
        user_home.join("Library"),
        user_home.join("Library").join("Caches"),
        user_home.join("Documents").join(".huma"),
        user_home.join("Desktop").join("Huma.app"),
        user_home.join("Downloads").join("huma"),
        user_home
            .join("Library")
            .join("Mobile Documents")
            .join(".huma"),
        user_home.join(".huma").join(".."),
        std::path::PathBuf::from("relative/path/.huma"),
        std::path::PathBuf::from("/tmp/bad\npath/.huma"),
    ] {
        assert!(
            is_forbidden_uninstall_path(&bad, &user_home),
            "expected forbidden path: {}",
            bad.display()
        );
    }

    // App bundle validation
    assert!(
        validate_app_uninstall_target(std::path::Path::new("/Applications/Huma.app"), &user_home)
            .is_ok()
    );
    assert!(validate_app_uninstall_target(
        &user_home.join("Applications").join("Huma.app"),
        &user_home
    )
    .is_ok());
    for bad_app in [
        std::path::PathBuf::from("/Applications"),
        std::path::PathBuf::from("/Applications/Safari.app"),
        std::path::PathBuf::from("/Volumes/Huma/Huma.app"),
        std::path::PathBuf::from("/private/var/folders/x/AppTranslocation/abc/d/Huma.app"),
        user_home.clone(),
        user_home.join("Documents").join("Huma.app"),
    ] {
        assert!(
            validate_app_uninstall_target(&bad_app, &user_home).is_err(),
            "expected app target rejection: {}",
            bad_app.display()
        );
    }

    // CLI binary validation: strictly `huma` / `huma.exe` inside allowlisted bin dirs
    assert!(validate_cli_uninstall_target(
        &huma_home.join("bin").join("huma"),
        &huma_home,
        &user_home
    )
    .is_ok());
    assert!(validate_cli_uninstall_target(
        &user_home.join(".local").join("bin").join("huma"),
        &huma_home,
        &user_home
    )
    .is_ok());
    assert!(validate_cli_uninstall_target(
        std::path::Path::new("/usr/local/bin/huma"),
        &huma_home,
        &user_home
    )
    .is_ok());
    for bad_cli in [
        user_home.join(".local").join("bin").join("bun"),
        user_home.join(".local").join("bin").join("node"),
        std::path::PathBuf::from("/usr/bin/huma"),
        user_home.join("random").join("huma"),
        std::path::PathBuf::from("/usr/local/bin"),
    ] {
        assert!(
            validate_cli_uninstall_target(&bad_cli, &huma_home, &user_home).is_err(),
            "expected CLI target rejection: {}",
            bad_cli.display()
        );
    }

    // Cache/autostart validation
    assert!(validate_cache_or_autostart_target(
        &user_home
            .join("Library")
            .join("Caches")
            .join("dev.huma.menubar"),
        &user_home
    )
    .is_ok());
    assert!(validate_cache_or_autostart_target(
        &user_home
            .join("Library")
            .join("Caches")
            .join("com.apple.Safari"),
        &user_home
    )
    .is_err());

    // HUMA_HOME purge validation
    assert!(validate_huma_home_purge_target(&huma_home, &user_home).is_ok());
    for bad_purge in [
        std::path::PathBuf::from("/"),
        user_home.clone(),
        std::path::PathBuf::from("/.huma"),
        user_home.join("projects"),
        user_home.join("Documents").join(".huma"),
    ] {
        assert!(
            validate_huma_home_purge_target(&bad_purge, &user_home).is_err(),
            "expected purge target rejection: {}",
            bad_purge.display()
        );
    }

    // Symlinked HUMA_HOME and symlinked Huma.app MUST be rejected
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let real_target = tmp.path().join("real-folder");
        fs::create_dir_all(&real_target).unwrap();
        let sym_home = user_home.join(".huma-link");
        symlink(&real_target, &sym_home).unwrap();
        assert!(validate_huma_home_purge_target(&sym_home, &user_home).is_err());

        let sym_app = user_home.join("Applications").join("Huma.app");
        fs::create_dir_all(sym_app.parent().unwrap()).unwrap();
        symlink(&real_target, &sym_app).unwrap();
        assert!(validate_app_uninstall_target(&sym_app, &user_home).is_err());
    }
}

#[test]
fn uninstall_execute_files_and_detached_helper_generation_are_safe_and_injection_free() {
    let tmp = TempDir::new().unwrap();
    let fake_home = tmp.path().join("fake-home");
    let huma_home = fake_home.join(".huma");
    let paths = HumaPaths::from_home(huma_home.clone());
    fs::create_dir_all(&paths.repo_dir).unwrap();
    fs::write(&paths.config_path, b"{}").unwrap();

    #[cfg(windows)]
    let bin_name = "huma.exe";
    #[cfg(not(windows))]
    let bin_name = "huma";
    let cli1 = huma_home.join("bin").join(bin_name);
    let cli2 = fake_home.join(".local").join("bin").join(bin_name);
    fs::create_dir_all(cli1.parent().unwrap()).unwrap();
    fs::create_dir_all(cli2.parent().unwrap()).unwrap();
    fs::write(&cli1, b"cli1").unwrap();
    fs::write(&cli2, b"cli2").unwrap();

    let fake_app = fake_home.join("Applications").join("Huma.app");
    let fake_exe = fake_app.join("Contents").join("MacOS").join("Huma");
    fs::create_dir_all(fake_exe.parent().unwrap()).unwrap();
    fs::write(&fake_exe, b"exe").unwrap();

    #[cfg(target_os = "macos")]
    let plist_path = {
        let agents = fake_home.join("Library").join("LaunchAgents");
        fs::create_dir_all(&agents).unwrap();
        let p = agents.join("dev.huma.daemon.plist");
        fs::write(&p, b"<plist/>").unwrap();
        let caches = fake_home
            .join("Library")
            .join("Caches")
            .join("dev.huma.menubar");
        fs::create_dir_all(&caches).unwrap();
        p
    };

    // 1. Execute with remove_cli = true, purge_data = false (spawn_helper = false in unit test)
    let res_keep_data = execute_uninstall_files_sync(
        &paths,
        &fake_home,
        Some(&fake_exe),
        false,
        &UninstallOptions {
            remove_cli: true,
            purge_data: false,
        },
        true,
        false,
    )
    .expect("execute uninstall keep data");

    assert!(res_keep_data.started);
    assert!(!cli1.exists(), "~/.huma/bin/huma removed immediately");
    assert!(!cli2.exists(), "~/.local/bin/huma removed immediately");
    assert!(
        huma_home.exists(),
        "~/.huma MUST be preserved when purge_data == false"
    );
    assert!(
        !res_keep_data
            .scheduled_for_exit
            .iter()
            .any(|p| p == &huma_home.to_string_lossy()),
        "~/.huma must NOT be scheduled when purge_data == false"
    );
    #[cfg(target_os = "macos")]
    {
        assert!(!plist_path.exists());
        assert!(res_keep_data
            .scheduled_for_exit
            .iter()
            .any(|p| p == &fake_app.to_string_lossy()));
    }

    // 2. With purge_data = true, huma_home IS scheduled for post-exit removal
    let res_purge = execute_uninstall_files_sync(
        &paths,
        &fake_home,
        Some(&fake_exe),
        false,
        &UninstallOptions {
            remove_cli: false,
            purge_data: true,
        },
        false,
        false,
    )
    .expect("execute uninstall purge data");
    assert!(res_purge
        .scheduled_for_exit
        .iter()
        .any(|p| p == &huma_home.to_string_lossy()));

    // 3. Helper scripts & positional argv builders (ZERO shell interpolation!)
    let unix_script = unix_uninstall_helper_script();
    assert!(unix_script.contains("for TARGET in \"$@\""));
    assert!(unix_script.contains("lsregister"));
    assert!(unix_script.contains("rm -f -- \"$SELF_SCRIPT\""));

    let win_script = windows_uninstall_helper_script();
    assert!(win_script.contains("ValueFromRemainingArguments=$true"));
    assert!(win_script.contains("Remove-Item -LiteralPath"));

    let script_path = tmp.path().join("helper.sh");
    let targets = vec![
        std::path::PathBuf::from("/Applications/Huma.app"),
        std::path::PathBuf::from("/Users/a b/Library/Caches/dev.huma.menubar"),
    ];
    let unix_argv = build_unix_uninstall_helper_argv(1234, &script_path, &targets);
    assert_eq!(unix_argv[0], "/bin/sh");
    assert_eq!(unix_argv[1], script_path.to_string_lossy());
    assert_eq!(unix_argv[2], "1234");
    assert_eq!(unix_argv[3], script_path.to_string_lossy());
    assert_eq!(unix_argv[4], "/Applications/Huma.app");
    assert_eq!(unix_argv[5], "/Users/a b/Library/Caches/dev.huma.menubar");

    let win_args = build_windows_uninstall_helper_args(1234, &script_path, &targets);
    assert!(win_args.contains(&"-File".to_string()));
    assert_eq!(win_args[win_args.len() - 2], "/Applications/Huma.app");
    assert_eq!(
        win_args[win_args.len() - 1],
        "/Users/a b/Library/Caches/dev.huma.menubar"
    );

    // 4. End-to-end POSIX /bin/sh syntax & shell-injection immunity test in isolated temp dir
    #[cfg(unix)]
    {
        fs::write(&script_path, unix_script).unwrap();
        let syntax = std::process::Command::new("/bin/sh")
            .arg("-n")
            .arg(&script_path)
            .status()
            .expect("run sh -n");
        assert!(syntax.success(), "uninstall helper must pass `sh -n`");

        let pwned_marker = tmp.path().join("pwned");
        let tricky_dir = tmp
            .path()
            .join(format!("dir with spaces $(touch {})", pwned_marker.display()));
        fs::create_dir_all(&tricky_dir).unwrap();
        fs::write(tricky_dir.join("file.txt"), b"x").unwrap();

        let argv = build_unix_uninstall_helper_argv(0, &script_path, std::slice::from_ref(&tricky_dir));
        let status = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .status()
            .expect("run uninstall helper");
        assert!(status.success());
        assert!(!tricky_dir.exists(), "target with spaces & $(...) removed cleanly");
        assert!(!script_path.exists(), "helper temp script cleaned itself up");
        assert!(
            !pwned_marker.exists(),
            "shell metacharacters in path MUST NEVER be evaluated"
        );
    }
}

// ---------------------------------------------------------------------------
// 13. Huma v2 Phase 3 — In-Process Pure-Rust Engine, Multi-Head DAG, FTS5,
//     DLP Audit, V1 Migration, Git Layout Export, Mode A Lazy Hydration /
//     Compact / GC & In-Process Tokio SyncService Lifecycle
// ---------------------------------------------------------------------------

#[tokio::test]
async fn v2_engine_end_to_end_init_ingest_dlp_multihead_search_synthesize_restore_export() {
    use huma_adapters::generic::jsonl_driver::write_jsonl_records;
    use huma_adapters::tier1::claude_code::encode_claude_project_path;
    use huma_adapters::tier1::pi::{encode_pi_project_path, list_pi_tree_leaf_ids};

    let tmp = TempDir::new().expect("tempdir");
    let fake_home = tmp.path().join("user-home");
    let huma_home = fake_home.join(".huma");
    let project_dir = fake_home.join("workspace").join("payment-engine");
    fs::create_dir_all(&project_dir).unwrap();

    let env = AdapterEnv::with_home(&fake_home).with_macos(true);
    let paths = HumaPaths::from_home(huma_home);
    let engine = V2Engine::with_adapter_env(paths.clone(), env.clone());

    // 1. Seed a realistic Claude Code JSONL transcript (EN + CJK + secret for DLP!)
    let conv_id = "11111111-2222-4333-8444-555555555555";
    let encoded_proj = encode_claude_project_path(&env, &project_dir);
    let claude_jsonl = fake_home
        .join(".claude")
        .join("projects")
        .join(&encoded_proj)
        .join(format!("{conv_id}.jsonl"));
    let leaked_secret = ["ghp", "_0123456789abcdefghijklmnopqrstuvwxyzABCD"].concat();
    write_jsonl_records(
        &claude_jsonl,
        &[
            json!({
                "type": "summary",
                "summary": "FastCDC Payment Refactor 重构支付模块",
                "sessionId": conv_id,
                "cwd": project_dir.to_string_lossy()
            }),
            json!({
                "type": "user",
                "uuid": "turn-1",
                "parentUuid": null,
                "sessionId": conv_id,
                "cwd": project_dir.to_string_lossy(),
                "timestamp": "2026-12-01T10:00:00.000Z",
                "message": {
                    "role": "user",
                    "content": format!("请协助重构支付模块，验证 FastCDC chunk deduplication，临时凭证 {leaked_secret}")
                }
            }),
            json!({
                "type": "assistant",
                "uuid": "turn-2",
                "parentUuid": "turn-1",
                "sessionId": conv_id,
                "cwd": project_dir.to_string_lossy(),
                "timestamp": "2026-12-01T10:00:05.000Z",
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-20250514",
                    "usage": { "input_tokens": 120, "output_tokens": 60 },
                    "content": [
                        { "type": "text", "text": "已完成重构支付模块设计，采用 FastCDC 内容分块与零知识加密。" }
                    ]
                }
            }),
        ],
    )
    .expect("seed claude code transcript");

    // 2. Init v2 store in-process (zero CLI / zero git)
    let init = engine
        .init_huma(
            Some("main"),
            Some("dev-mac-e2e"),
            Some("Mac Studio E2E"),
        )
        .await
        .expect("init_huma");
    assert!(!init.already_initialized);
    assert!(paths.is_initialized());
    assert!(paths.v2_db_path.is_file());
    assert_eq!(init.config["deviceId"], "dev-mac-e2e");

    // Second init reports already_initialized = true
    let init2 = engine
        .init_huma(None, None, None)
        .await
        .expect("second init_huma");
    assert!(init2.already_initialized);

    // 3. Detect harnesses + live sessions via AdapterRegistry::with_all_defaults
    let harnesses = engine.detect_harnesses().await;
    assert!(harnesses.harnesses.len() >= 30);
    let claude_item = harnesses
        .harnesses
        .iter()
        .find(|h| h.harness == "claude-code")
        .expect("claude-code item");
    assert!(claude_item.detected);

    let live = engine.list_live_sessions(None, true).await;
    assert_eq!(live.len(), 1);

    // 4. Ingest sessions in-process (triggers DLP redaction + FastCDC CAS + FTS5 indexing)
    let ingest = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .expect("ingest_sessions");
    assert_eq!(ingest.created, 1);
    assert!(ingest.total_turns_added >= 2);
    assert!(
        ingest.dlp_findings_count >= 1,
        "DLP scanner MUST detect and redact embedded GitHub PAT"
    );

    // 5. Status & Projects & Sessions list with v2 multi-head + DLP summary fields
    let status = engine.get_status(true).await.expect("get_status");
    assert_eq!(status.device_id, "dev-mac-e2e");
    assert_eq!(status.total_projects, 1);
    assert_eq!(status.total_sessions, 1);
    assert_eq!(status.live_sessions_count, 1);
    // status_response_from_value compatibility check
    let status_val = serde_json::to_value(&status).unwrap();
    let _roundtrip = status_response_from_value(&paths, &status_val);

    let projects = engine.list_projects_sync().expect("list_projects_sync");
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].session_count, 1);

    let listed = engine
        .list_sessions(None, None, false, true)
        .await
        .expect("list_sessions");
    assert_eq!(listed.sessions.len(), 1);
    let s0 = &listed.sessions[0];
    let session_id = s0["sessionId"]
        .as_str()
        .expect("sessionId string")
        .to_string();
    let project_fp = s0["projectFingerprint"]
        .as_str()
        .expect("projectFingerprint")
        .to_string();
    let session_slug = s0["meta"]["slug"].as_str().expect("slug").to_string();
    assert_eq!(s0["headCount"], 1);
    assert!(s0["dlpRedactionsCount"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(s0["hasUnhydratedMirror"], false);
    let heads_arr = s0["heads"].as_array().expect("heads array");
    assert_eq!(heads_arr.len(), 1);
    let head1_id = heads_arr[0]["headId"]
        .as_str()
        .expect("head1 id")
        .to_string();

    // 6. Verify DLP Audit Events contain redaction metadata and NEVER leak raw secret
    let audit = engine
        .get_dlp_audit(Some(&session_id), None, 50)
        .expect("get_dlp_audit");
    assert!(
        !audit.is_empty(),
        "DLP audit log must record redaction event"
    );
    let audit_json = serde_json::to_string(&audit).unwrap();
    assert!(
        !audit_json.contains(&leaked_secret),
        "raw secret MUST NEVER appear in DLP audit DTO"
    );

    // 7. FTS5 search: both English ("FastCDC") and Chinese ("重构支付") queries hit cleanly!
    let search_en = engine
        .search_sessions("FastCDC", None, None, 20)
        .expect("search EN");
    assert_eq!(search_en.query, "FastCDC");
    assert!(
        !search_en.session_hits.is_empty() || !search_en.turn_hits.is_empty(),
        "FTS5 English query must find ingested session/turns"
    );
    assert!(
        !serde_json::to_string(&search_en)
            .unwrap()
            .contains(&leaked_secret),
        "FTS5 index MUST NOT contain unredacted secret"
    );

    let search_zh = engine
        .search_sessions("重构支付", None, None, 20)
        .expect("search ZH");
    assert!(
        !search_zh.session_hits.is_empty() || !search_zh.turn_hits.is_empty(),
        "FTS5 Chinese query must find ingested session/turns"
    );

    // 8. Fork a second head via create_branch -> verify headCount == 2 & explicit headId detail
    let forked = engine
        .create_branch("experiment-v2", Some(&head1_id), false)
        .expect("create_branch fork");
    let head2_id = forked["name"].as_str().expect("fork head id").to_string();
    assert_ne!(head1_id, head2_id);

    let detail_h2 = engine
        .get_session_detail(
            &project_fp,
            &session_slug,
            Some(&session_id),
            Some(&head2_id),
            None,
        )
        .expect("get_session_detail with explicit headId");
    assert_eq!(detail_h2.session_id.as_deref(), Some(session_id.as_str()));
    assert_eq!(detail_h2.active_head_id.as_deref(), Some(head2_id.as_str()));
    assert_eq!(detail_h2.heads.len(), 2);
    assert!(!detail_h2.dlp_audit_events.is_empty());
    let detail_turns_json = serde_json::to_string(&detail_h2.turns).unwrap();
    assert!(
        !detail_turns_json.contains(&leaked_secret),
        "hydrated turns MUST have secret redacted"
    );

    // 9. Explicit multi-head synthesis (ADR-4) -> creates continuation head with 2 parent refs
    let synth = engine
        .synthesize_heads(
            &session_id,
            vec![head1_id.clone(), head2_id.clone()],
            Some("Synthesized Payment Plan".to_string()),
            Some("Combined main and experiment-v2 heads".to_string()),
            Some("claude-code".to_string()),
        )
        .expect("synthesize_heads");
    assert_eq!(synth.session_id, session_id);
    assert!(!synth.turn_hash.is_empty());
    assert!(!synth.snapshot_hash.is_empty());
    assert_ne!(synth.new_head_id, head1_id);
    assert_ne!(synth.new_head_id, head2_id);

    let after_synth = engine
        .list_sessions(Some(&project_fp), None, false, true)
        .await
        .expect("list_sessions after synthesize");
    assert_eq!(after_synth.sessions[0]["headCount"], 3);

    // 10. Pure-Rust checkpoint, refs, log, and diff (ZERO git subprocess!)
    let cp = engine
        .create_checkpoint(
            Some("before-launch"),
            Some("Pre-launch snapshot"),
            Some(&project_fp),
            Some(&session_slug),
        )
        .await
        .expect("create_checkpoint");
    assert_eq!(cp["name"], "before-launch");
    assert_eq!(cp["tagName"], "checkpoint/before-launch");

    let refs = engine.list_refs().expect("list_refs");
    assert!(!refs.local_branches.is_empty());
    assert!(refs
        .checkpoints
        .iter()
        .any(|c| c.name == "before-launch"));

    let log = engine
        .list_log(50, 0, None, Some(&project_fp), None)
        .expect("list_log");
    assert!(!log.entries.is_empty());

    let diff = engine
        .diff(Some(&head1_id), Some(&synth.new_head_id), None)
        .expect("diff between heads");
    assert!(diff.is_object());

    // 11. Restore head via checkout_session (both Claude Code anti-overwrite & Pi multi-head tree!)
    let restore_claude = engine
        .checkout_session(
            &session_slug,
            Some(&project_fp),
            Some(&session_slug),
            Some(&session_id),
            Some(&synth.new_head_id),
            None,
            Some("claude-code"),
            Some("native"),
            false,
            false,
            None,
        )
        .await
        .expect("checkout_session to claude-code");
    assert_eq!(restore_claude["kind"], "session_restored");
    assert_eq!(restore_claude["restore"]["harness"], "claude-code");
    let restored_conv_id = restore_claude["restore"]["conversationId"]
        .as_str()
        .expect("conversationId");
    assert_ne!(
        restored_conv_id, conv_id,
        "Restoring a different head MUST use collision-free conversation ID (never overwrite original!)"
    );

    // Create a second divergent head off the shared prefix so Pi multi-head restore has 2 distinct leaves
    let synth_alt = engine
        .synthesize_heads(
            &session_id,
            vec![head1_id.clone(), head2_id.clone()],
            Some("Alternative Branch B".to_string()),
            Some("Parallel branch with distinct tip turn for Pi multi-head tree test".to_string()),
            Some("pi".to_string()),
        )
        .expect("synthesize alternative branch");
    assert_ne!(synth_alt.new_head_id, synth.new_head_id);

    // Restore to Pi (multi-head tree coexistence with sibling heads!)
    let restore_pi = engine
        .checkout_session(
            &session_slug,
            Some(&project_fp),
            Some(&session_slug),
            Some(&session_id),
            Some(&synth.new_head_id),
            None,
            Some("pi"),
            Some("native"),
            false,
            false,
            None,
        )
        .await
        .expect("checkout_session to pi");
    assert_eq!(restore_pi["kind"], "session_restored");
    assert_eq!(restore_pi["restore"]["harness"], "pi");
    let pi_native_path = restore_pi["restore"]["nativePath"]
        .as_str()
        .expect("Pi nativePath");
    let leaves = list_pi_tree_leaf_ids(std::path::Path::new(pi_native_path))
        .expect("list Pi tree leaf IDs");
    assert!(
        leaves.len() >= 2,
        "Pi multi-head restore should preserve sibling branches in native JSONL tree (got {} leaves)",
        leaves.len()
    );
    let _pi_encoded = encode_pi_project_path(&env, &project_dir);

    // 12. Human-readable Git layout export (`export_git_layout`)
    let export_dir = tmp.path().join("git-export");
    let exported = engine
        .export_git_layout(
            &export_dir.to_string_lossy(),
            Some(&project_fp),
            Some(&session_id),
            None,
            false,
        )
        .expect("export_git_layout");
    assert_eq!(exported.projects_exported, 1);
    assert_eq!(exported.sessions_exported, 1);
    assert!(exported.heads_exported >= 3);
    assert!(exported.turns_exported >= 2);
    assert!(export_dir.join(&project_fp).join("project.yaml").is_file());
    assert!(export_dir.join(&project_fp).join("sessions").is_dir());
}

#[tokio::test]
async fn v2_v1_migration_status_and_non_destructive_run() {
    let tmp = TempDir::new().expect("tempdir");
    let fake_home = tmp.path().join("user-home");
    let huma_home = fake_home.join(".huma");
    let paths = HumaPaths::from_home(huma_home);
    let env = AdapterEnv::with_home(&fake_home).with_macos(true);
    let engine = V2Engine::with_adapter_env(paths.clone(), env);

    // Before v1 repo exists -> migration not needed
    let initial_status = engine.get_v1_migration_status();
    assert!(!initial_status.v1_repo_exists);
    assert!(!initial_status.migrated);
    assert!(!paths.migration_prompt_needed());

    // Seed synthetic v1 `~/.huma/repo/` layout
    let proj_dir = paths.projects_dir.join("fp-legacy-v1");
    let sess_dir = proj_dir.join("sessions").join("legacy-migration-chat");
    fs::create_dir_all(sess_dir.join("turns")).unwrap();
    fs::write(
        proj_dir.join("project.yaml"),
        "schemaVersion: 1\nfingerprint: fp-legacy-v1\nname: Legacy App\nkind: git\ncreatedAt: '2026-11-01T00:00:00Z'\nupdatedAt: '2026-11-01T00:00:00Z'\n",
    )
    .unwrap();
    fs::write(
        sess_dir.join("meta.yaml"),
        "schemaVersion: 1\nid: legacy-s1\nslug: legacy-migration-chat\ntitle: Legacy V1 Chat\nsourceHarness: codex\nsourceDevice: old-mac\ncreatedAt: '2026-11-01T01:00:00Z'\nupdatedAt: '2026-11-01T02:00:00Z'\n",
    )
    .unwrap();
    let original_turn = serde_json::to_string_pretty(&json!({
        "schemaVersion": 1,
        "id": "turn-v1-001",
        "sequence": 1,
        "role": "user",
        "type": "message",
        "sourceHarness": "codex",
        "sourceDevice": "old-mac",
        "createdAt": "2026-11-01T01:05:00Z",
        "content": "Migrate this legacy v1 conversation into v2 SQLite + CAS."
    }))
    .unwrap();
    let v1_turn_path = sess_dir.join("turns").join("0001_oldmac_t1.json");
    fs::write(&v1_turn_path, &original_turn).unwrap();
    fs::write(sess_dir.join("context.md"), "# Legacy Context\nNotes.\n").unwrap();

    // Now migrationPromptNeeded == true!
    let pending_status = engine.get_v1_migration_status();
    assert!(pending_status.v1_repo_exists);
    assert!(!pending_status.migrated);
    assert!(paths.migration_prompt_needed());

    // Initialize v2 store and run non-destructive migration
    engine
        .init_huma(None, Some("dev-migrator"), Some("Migrator Mac"))
        .await
        .expect("init_huma");
    let report = engine
        .run_v1_migration(None, false)
        .expect("run_v1_migration");
    assert!(report.v1_untouched);
    assert_eq!(report.projects_migrated, 1);
    assert_eq!(report.sessions_migrated, 1);
    assert!(report.turns_migrated >= 1);
    assert!(paths.v2_migration_report_path.is_file());

    // Original v1 repo file is completely untouched on disk
    assert_eq!(fs::read_to_string(&v1_turn_path).unwrap(), original_turn);

    // Status flips to migrated = true, migrationPromptNeeded = false
    let done_status = engine.get_v1_migration_status();
    assert!(done_status.v1_repo_exists);
    assert!(done_status.migrated);
    assert!(!paths.migration_prompt_needed());

    // Migrated session is immediately queryable in v2 list_sessions
    let listed = engine
        .list_sessions(None, None, false, true)
        .await
        .expect("list_sessions after migration");
    assert_eq!(listed.sessions.len(), 1);
    assert_eq!(listed.sessions[0]["meta"]["title"], "Legacy V1 Chat");
}

#[tokio::test]
async fn v2_mode_a_remote_push_hydrate_quota_compact_gc_and_new_providers() {
    use huma_adapters::generic::jsonl_driver::write_jsonl_records;
    use huma_adapters::tier1::claude_code::encode_claude_project_path;
    use huma_core::ids::{HeadId, SessionId};
    use std::str::FromStr;

    let tmp = TempDir::new().expect("tempdir");
    let fake_home = tmp.path().join("user-home");
    let huma_home = fake_home.join(".huma");
    let project_dir = fake_home.join("repo-sync-demo");
    let remote_dir = tmp.path().join("remote-object-store");
    fs::create_dir_all(&project_dir).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();

    let env = AdapterEnv::with_home(&fake_home).with_macos(true);
    let paths = HumaPaths::from_home(huma_home);
    let engine = V2Engine::with_adapter_env(paths.clone(), env.clone());

    engine
        .init_huma(None, Some("dev-sync-a"), Some("Sync Mac A"))
        .await
        .expect("init_huma");

    // 1. Verify v2 personal provider ("oss") persists credentials strictly in 0600 credentials.json
    //    and legacy "huma-server" provider is cleanly rejected.
    let oss = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "aliyun-oss".to_string(),
            mode: "add".to_string(),
            provider: "oss".to_string(),
            url: "oss://my-oss-bucket/huma".to_string(),
            endpoint: Some("https://oss-cn-hangzhou.aliyuncs.com".to_string()),
            region: Some("oss-cn-hangzhou".to_string()),
            access_key_id: Some("LTAI5tTestKeyId".to_string()),
            secret_access_key: Some("OssSuperSecretKey123".to_string()),
            hydration_mode: Some("on-demand".to_string()),
            enc_tier: Some("e2ee-passphrase".to_string()),
            encryption_passphrase: Some("oss-vault-pass".to_string()),
            ..Default::default()
        },
    )
    .expect("upsert oss remote");
    assert_eq!(oss.kind, "oss");
    assert_eq!(oss.provider_hint, "oss");
    assert_eq!(oss.hydration_mode.as_deref(), Some("on-demand"));
    assert_eq!(oss.enc_tier.as_deref(), Some("e2ee-passphrase"));
    assert!(oss.has_stored_credentials);
    assert!(oss.has_encryption_passphrase);

    let enterprise_err = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "corp-server".to_string(),
            mode: "add".to_string(),
            provider: "huma-server".to_string(),
            url: "https://sync.corp.example.com".to_string(),
            bearer_token: Some("huma_ent_tok_secret_999".to_string()),
            ..Default::default()
        },
    )
    .expect_err("huma-server provider must be rejected");
    assert_eq!(enterprise_err.code, "INVALID_INPUT");

    let raw_cfg = fs::read_to_string(&paths.config_path).unwrap();
    assert!(!raw_cfg.contains("OssSuperSecretKey123"));
    assert!(!raw_cfg.contains("huma_ent_tok_secret_999"));
    assert!(!raw_cfg.contains("oss-vault-pass"));

    // 2. Configure local Mode A object store remote with on-demand hydration + E2EE passphrase
    let local_remote = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "local-store".to_string(),
            mode: "add".to_string(),
            provider: "local".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            hydration_mode: Some("on-demand".to_string()),
            enc_tier: Some("e2ee-passphrase".to_string()),
            encryption_passphrase: Some("e2ee-local-test-pass".to_string()),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .expect("upsert local Mode A remote");
    assert_eq!(local_remote.kind, "local");
    assert!(local_remote.is_default);

    // 3. Seed and ingest a session with enough payload to create chunks
    let conv_id = "22222222-3333-4444-8555-666666666666";
    let encoded_proj = encode_claude_project_path(&env, &project_dir);
    let claude_jsonl = fake_home
        .join(".claude")
        .join("projects")
        .join(&encoded_proj)
        .join(format!("{conv_id}.jsonl"));
    write_jsonl_records(
        &claude_jsonl,
        &[
            json!({
                "type": "summary",
                "summary": "Mode A Sync & Lazy Hydration Test",
                "sessionId": conv_id,
                "cwd": project_dir.to_string_lossy()
            }),
            json!({
                "type": "user",
                "uuid": "u-1",
                "parentUuid": null,
                "sessionId": conv_id,
                "cwd": project_dir.to_string_lossy(),
                "timestamp": "2026-12-02T10:00:00.000Z",
                "message": {
                    "role": "user",
                    "content": "Verify Mode A push, on-demand hydration, quota, compact, and GC."
                }
            }),
        ],
    )
    .unwrap();

    engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .expect("ingest session");

    let listed = engine
        .list_sessions(None, None, false, true)
        .await
        .expect("list_sessions");
    let session_id = listed.sessions[0]["sessionId"].as_str().unwrap().to_string();
    let head_id = listed.sessions[0]["heads"][0]["headId"]
        .as_str()
        .unwrap()
        .to_string();

    // 4. Verify remote & Push pending outbox events to local Mode A store
    let verify = verify_remote(&paths, Some("local-store".to_string()))
        .await
        .expect("verify_remote");
    assert!(verify.ok);

    let (pushed_name, push_report) = push_remote(&paths, &engine, Some("local-store"))
        .await
        .expect("push_remote");
    assert_eq!(pushed_name, "local-store");
    assert!(push_report.events_pushed >= 1);
    assert!(push_report.chunks_uploaded >= 1);

    // 5. Probe v2 remote quota
    let quota = get_remote_quota(&paths, Some("local-store".to_string()))
        .await
        .expect("get_remote_quota");
    assert!(quota.supported);
    assert!(quota.total_used_bytes > 0);
    assert!(quota.wal_count.unwrap_or(0) >= 1);

    // 6. Simulate missing local CAS chunk -> verify on-demand hydrate_head downloads missing chunks!
    let (db, cas, _clock) = engine.open_store().expect("open_store");
    let sid = SessionId::from_str(&session_id).unwrap();
    let hid = HeadId::parse(&head_id).unwrap();
    let head = db.get_head(sid, &hid).unwrap().expect("head");
    let snap_hash = head.head_snapshot_hash.as_ref().expect("head snapshot hash");
    let snap = db.get_snapshot(snap_hash).unwrap().expect("snapshot");
    let mut removed_any = false;
    for art in &snap.artifacts {
        for chunk_hash in &art.chunk_hashes {
            let chunk_path = cas.chunk_path(chunk_hash.as_str()).expect("chunk path");
            if chunk_path.is_file() {
                fs::remove_file(&chunk_path).expect("evict local CAS chunk");
                removed_any = true;
            }
        }
    }
    assert!(removed_any, "must have at least one local CAS chunk to evict");

    let hydrated = engine
        .hydrate_head(&session_id, &head_id, Some("local-store"))
        .await
        .expect("hydrate_head downloads missing chunks");
    assert_eq!(hydrated.session_id, session_id);
    assert_eq!(hydrated.head_id, head_id);
    assert!(hydrated.chunks_downloaded >= 1);
    assert!(hydrated.bytes_downloaded > 0);
    assert!(hydrated.hydrated);

    // 7. Explicit Compact & GC (both dry_run=true and dry_run=false) + rotate_remote delegation
    let compact_dry = compact_remote(&paths, Some("local-store"), true, 1)
        .await
        .expect("compact_remote dry_run");
    assert!(compact_dry.dry_run);
    assert!(compact_dry.wal_segments_compacted >= 1);

    let compact_real = compact_remote(&paths, Some("local-store"), false, 1)
        .await
        .expect("compact_remote real");
    assert!(!compact_real.dry_run);
    assert!(compact_real.epoch_id.is_some());
    assert!(compact_real.bytes_written > 0);

    let gc_dry = gc_remote(&paths, Some("local-store"), true, 7, true, true)
        .await
        .expect("gc_remote dry_run");
    assert!(gc_dry.dry_run);

    let gc_real = gc_remote(&paths, Some("local-store"), false, 0, true, true)
        .await
        .expect("gc_remote real");
    assert!(!gc_real.dry_run);

    let rotate = rotate_remote(
        &paths,
        Some("local-store".to_string()),
        Some(true),
        Some(true),
        Some(true),
        None,
        Some(7),
        None,
        None,
    )
    .await
    .expect("rotate_remote delegates to v2 compact+gc");
    assert!(rotate.dry_run);
    assert_eq!(rotate.remote_name, "local-store");
}

#[tokio::test]
async fn v2_sync_service_lifecycle_idle_parser_and_tool_availability() {
    // 1. Tool availability reports pure in-process engine (zero external huma/git/wrangler required)
    let tools = check_tool_availability();
    assert!(tools.huma_cli);
    assert_eq!(tools.huma_cli_path.as_deref(), Some("in-process"));
    assert!(!tools.git);
    assert!(!tools.wrangler);

    // 2. macOS IOHIDSystem HIDIdleTime parser (nanoseconds -> seconds)
    let ioreg_sample = r#"
    +-o IOHIDSystem  <class IOHIDSystem, id 0x100000412, registered, matched, active, busy 0 (0 ms), retain 15>
        {
          "HIDIdleTime" = 42500000000
        }
    "#;
    assert_eq!(parse_macos_hid_idle_seconds(ioreg_sample), Some(42));
    assert_eq!(parse_macos_hid_idle_seconds("no idle time here"), None);

    // 3. Full in-process Tokio SyncService lifecycle: start -> pause -> resume -> sync_now -> logs -> stop
    let tmp = TempDir::new().expect("tempdir");
    let fake_home = tmp.path().join("user-home");
    let huma_home = fake_home.join(".huma");
    fs::create_dir_all(&fake_home).unwrap();

    let env = AdapterEnv::with_home(&fake_home).with_macos(true);
    let paths = HumaPaths::from_home(huma_home);
    let engine = Arc::new(V2Engine::with_adapter_env(paths.clone(), env));
    engine
        .init_huma(None, Some("dev-sync-svc"), Some("SyncService Host"))
        .await
        .expect("init_huma");

    let svc = Arc::new(SyncService::new(paths.clone(), engine.clone()));
    let state_events = Arc::new(std::sync::Mutex::new(Vec::<bool>::new()));
    let state_events_cb = state_events.clone();
    svc.set_state_change_callback(Arc::new(move |report| {
        if let Ok(mut guard) = state_events_cb.lock() {
            guard.push(report.running);
        }
    }));

    // Start in-process background sync task
    let started = svc
        .start(Some(60.0), Some(30.0), None, Some(false))
        .await
        .expect("start sync service");
    assert!(started.running);
    assert_eq!(started.pid, Some(std::process::id()));

    // Pause
    let paused = svc.pause().await.expect("pause sync service");
    assert!(paused.running);
    assert!(paused.paused);
    assert_eq!(
        paused
            .state
            .as_ref()
            .and_then(|s| s.get("phase"))
            .and_then(Value::as_str),
        Some("paused")
    );

    // Resume
    let resumed = svc.resume().await.expect("resume sync service");
    assert!(resumed.running);
    assert!(!resumed.paused);

    // Trigger immediate in-process sync_now
    let synced = svc
        .sync_now(None, Some(false))
        .await
        .expect("sync_now");
    assert!(synced.completed);
    assert!(synced.triggered);

    // Logs written to ~/.huma/v2/sync.log
    assert!(paths.v2_sync_log_path.is_file());
    let logs = svc.read_logs_sync(50);
    assert!(!logs.lines.is_empty());

    // Stop cleanly
    let stopped = svc.stop(false).await.expect("stop sync service");
    assert!(stopped.was_running);
    assert!(stopped.stopped);
    assert!(!svc.status().await.running);
    assert!(
        !state_events.lock().unwrap().is_empty(),
        "SyncService MUST push state-change notifications"
    );
}

// ---------------------------------------------------------------------------
// 14. Backwards Compatibility — Legacy `huma-server` entries in config/credentials
// ---------------------------------------------------------------------------

#[tokio::test]
async fn legacy_huma_server_config_and_credentials_handled_gracefully() {
    use crate::config::{clear_remote_credentials, has_remote_credentials, load_credentials};
    use crate::remotes::{list_remotes_sync, resolve_target_remote_name, verify_remote};

    let tmp = TempDir::new().expect("tempdir");
    let fake_home = tmp.path().join("user-home");
    let huma_home = fake_home.join(".huma");
    let local_dir = tmp.path().join("local-backup");
    fs::create_dir_all(&huma_home).unwrap();
    fs::create_dir_all(&local_dir).unwrap();

    let paths = HumaPaths::from_home(huma_home);

    // Seed legacy credentials.json containing both removed "huma-server" and active "s3"
    let legacy_creds = serde_json::json!({
        "schemaVersion": 2,
        "remotes": {
            "corp-legacy": {
                "kind": "huma-server",
                "bearerToken": "legacy_token_xyz",
                "encryptionPassphrase": "legacy_passphrase"
            },
            "my-r2": {
                "kind": "s3",
                "accessKeyId": "AKIA_PERSONAL",
                "secretAccessKey": "SECRET_PERSONAL",
                "accountId": "acct123"
            }
        },
        "encryption": {
            "my-r2": "personal-e2ee-pass"
        },
        "updatedAt": "2026-12-01T00:00:00Z"
    });
    fs::write(
        &paths.credentials_path,
        serde_json::to_string_pretty(&legacy_creds).unwrap(),
    )
    .unwrap();

    // Seed legacy config.json containing both removed "huma-server" (as defaultRemote) and active personal remotes
    let legacy_cfg = serde_json::json!({
        "version": 2,
        "defaultRemote": "corp-legacy",
        "remotes": {
            "corp-legacy": {
                "kind": "huma-server",
                "url": "https://sync.corp.example.com",
                "encTier": "enterprise-kms",
                "updatedAt": "2026-12-01T00:00:00Z"
            },
            "my-r2": {
                "kind": "cf-r2",
                "url": "r2://my-bucket/huma",
                "accountId": "acct123",
                "updatedAt": "2026-12-01T00:00:00Z"
            },
            "local-vault": {
                "kind": "local",
                "url": local_dir.to_string_lossy().to_string(),
                "updatedAt": "2026-12-01T00:00:00Z"
            }
        }
    });
    fs::write(
        &paths.config_path,
        serde_json::to_string_pretty(&legacy_cfg).unwrap(),
    )
    .unwrap();

    // 1. load_credentials MUST NOT fail on legacy "huma-server" entries and preserves personal creds
    let creds = load_credentials(&paths).expect("load_credentials must tolerate legacy huma-server");
    assert!(has_remote_credentials(&creds, "my-r2"));
    assert!(!has_remote_credentials(&creds, "corp-legacy"));

    // 2. list_remotes_sync skips legacy "huma-server", preserves personal remotes, and clears legacy default
    let listed = list_remotes_sync(&paths).expect("list_remotes_sync must tolerate legacy huma-server");
    assert_eq!(listed.default_remote, None);
    let names: Vec<&str> = listed.remotes.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["local-vault", "my-r2"]);
    assert!(listed.remotes.iter().find(|r| r.name == "my-r2").unwrap().has_stored_credentials);

    // 3. Direct lookup/verify of legacy "huma-server" returns clean UNSUPPORTED_REMOTE error (no panic)
    let resolve_err = resolve_target_remote_name(&paths, Some("corp-legacy"))
        .expect_err("legacy huma-server must return UNSUPPORTED_REMOTE");
    assert_eq!(resolve_err.code, "UNSUPPORTED_REMOTE");
    let verify_err = verify_remote(&paths, Some("corp-legacy".to_string()))
        .await
        .expect_err("verify_remote on legacy huma-server must return UNSUPPORTED_REMOTE");
    assert_eq!(verify_err.code, "UNSUPPORTED_REMOTE");

    // 4. clear_remote_credentials cleans up the legacy entry while preserving personal R2 credentials
    let (removed_creds, _) =
        clear_remote_credentials(&paths, "corp-legacy").expect("clear legacy credentials");
    assert!(removed_creds);
    let after_raw = fs::read_to_string(&paths.credentials_path).unwrap();
    assert!(!after_raw.contains("corp-legacy"));
    assert!(after_raw.contains("AKIA_PERSONAL"));
}

#[tokio::test]
async fn v2_ipc_dto_session_artifact_entry_and_dlp_audit_id_serialization() {
    use crate::types::{DlpAuditEventItem, SessionArtifactEntry};
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, OrgId, ProjectId};
    use huma_core::ingest::{ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn};
    use huma_core::model::{
        ArtifactKind, ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType,
    };
    use huma_core::traits::DlpPolicy;

    // 1. Direct JSON serialization contract assertion for SessionArtifactEntry
    let mirror_entry = SessionArtifactEntry {
        relative_name: "native/conversation.db".to_string(),
        is_blob_pointer: true,
        size_bytes: 4096,
        artifact_kind: Some("native_mirror".to_string()),
        hydrated: Some(false),
        dlp_status: Some("stripped_by_policy".to_string()),
        is_native_mirror: true,
        dlp_redacted: true,
    };
    let serialized = serde_json::to_value(&mirror_entry).expect("serialize SessionArtifactEntry");
    assert_eq!(serialized["relativeName"], "native/conversation.db");
    assert_eq!(serialized["isBlobPointer"], true);
    assert_eq!(serialized["sizeBytes"], 4096);
    assert_eq!(serialized["artifactKind"], "native_mirror");
    assert_eq!(serialized["hydrated"], false);
    assert_eq!(serialized["dlpStatus"], "stripped_by_policy");
    assert_eq!(serialized["isNativeMirror"], true);
    assert_eq!(serialized["dlpRedacted"], true);

    // 2. End-to-end `get_session_detail` & `get_dlp_audit` DTO serialization from real V2Engine
    let tmp = TempDir::new().expect("tempdir");
    let fake_home = tmp.path().join("home");
    let huma_home = fake_home.join(".huma");
    fs::create_dir_all(&fake_home).unwrap();
    let env = AdapterEnv::with_home(&fake_home).with_macos(true);
    let paths = HumaPaths::from_home(huma_home);
    let engine = V2Engine::with_adapter_env(paths, env);
    engine
        .init_huma(None, Some("dev-dto-check"), Some("DTO Check Mac"))
        .await
        .expect("init_huma");

    let proj_id = ProjectId::new("git-dtocheck00000001").unwrap();
    let (db, cas, clock) = engine.open_store().unwrap();

    // Session 1: clean hydrated native mirror + user artifact
    let clean_ingested = ingest_exported_session(
        &IngestRequest {
            org_id: OrgId::new("local").unwrap(),
            device_id: engine.resolve_device_id(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-dto-clean".to_string()),
            title: "Clean Native Mirror Session".to_string(),
            project_identity_override: Some(ProjectIdentity {
                project_id: proj_id.clone(),
                name: "dto-repo".to_string(),
                kind: ProjectKind::Git,
                root_path: None,
                git_root_commit: Some("6666666666666666666666666666666666666666".to_string()),
                git_remote_url: None,
                raw_git_remote_url: None,
                code_commit_sha: None,
                code_branch: None,
            }),
            created_at: "2026-12-03T14:00:00Z".to_string(),
            updated_at: "2026-12-03T14:00:05Z".to_string(),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "Clean session with hydrated native mirror".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-03T14:00:01Z".to_string(),
                metadata: None,
            }],
            artifacts: vec![
                IngestArtifact {
                    relative_path: "native/clean.pb".to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    bytes: b"clean-native-mirror-payload".to_vec(),
                    mime_type: Some("application/octet-stream".to_string()),
                },
                IngestArtifact {
                    relative_path: "notes.md".to_string(),
                    artifact_kind: ArtifactKind::User,
                    bytes: b"User notes with secret AWS key AKIAIOSFODNN7EXAMPLE".to_vec(),
                    mime_type: Some("text/markdown".to_string()),
                },
            ],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        &DefaultDlpScanner::new(),
        &DlpPolicy::enterprise_default(),
    )
    .expect("ingest clean mirror + redacted user artifact");

    // Session 2: DLP-stripped native mirror (contains secret in binary mirror -> StrippedByPolicy)
    let stripped_ingested = ingest_exported_session(
        &IngestRequest {
            org_id: OrgId::new("local").unwrap(),
            device_id: engine.resolve_device_id(),
            harness: HarnessId::Antigravity,
            conversation_id: Some("conv-dto-stripped".to_string()),
            title: "Stripped Native Mirror Session".to_string(),
            project_identity_override: Some(ProjectIdentity {
                project_id: proj_id.clone(),
                name: "dto-repo".to_string(),
                kind: ProjectKind::Git,
                root_path: None,
                git_root_commit: Some("6666666666666666666666666666666666666666".to_string()),
                git_remote_url: None,
                raw_git_remote_url: None,
                code_commit_sha: None,
                code_branch: None,
            }),
            created_at: "2026-12-03T14:01:00Z".to_string(),
            updated_at: "2026-12-03T14:01:05Z".to_string(),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "Mirror contains secret token".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-03T14:01:01Z".to_string(),
                metadata: None,
            }],
            artifacts: vec![IngestArtifact {
                relative_path: "native/secret.pb".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: [
                    "binary-blob-containing-ghp",
                    "_1234567890abcdefghijklmnopqrstuvwxyz1234",
                ]
                .concat()
                .into_bytes(),
                mime_type: Some("application/octet-stream".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        &DefaultDlpScanner::new(),
        &DlpPolicy::enterprise_default(),
    )
    .expect("ingest stripped mirror");

    // Verify clean session detail JSON
    let detail_clean = engine
        .get_session_detail(
            proj_id.as_str(),
            "",
            Some(&clean_ingested.session_id.to_string()),
            None,
            None,
        )
        .expect("get_session_detail clean");
    let clean_json = serde_json::to_value(&detail_clean).unwrap();
    let clean_arts = clean_json["artifacts"].as_array().unwrap();
    let native_clean = clean_arts
        .iter()
        .find(|a| a["relativeName"] == "native/clean.pb")
        .expect("clean native mirror entry");
    assert_eq!(native_clean["isNativeMirror"], true);
    assert_eq!(native_clean["dlpRedacted"], false);
    assert_eq!(native_clean["artifactKind"], "native_mirror");
    assert_eq!(native_clean["dlpStatus"], "clean");
    assert_eq!(native_clean["hydrated"], true);

    let redacted_notes = clean_arts
        .iter()
        .find(|a| a["relativeName"] == "notes.md")
        .expect("redacted user artifact entry");
    assert_eq!(redacted_notes["isNativeMirror"], false);
    assert_eq!(redacted_notes["dlpRedacted"], true);
    assert_eq!(redacted_notes["artifactKind"], "user");
    assert_eq!(redacted_notes["dlpStatus"], "redacted");
    assert_eq!(redacted_notes["hydrated"], true);

    // Verify stripped mirror detail JSON
    let detail_stripped = engine
        .get_session_detail(
            proj_id.as_str(),
            "",
            Some(&stripped_ingested.session_id.to_string()),
            None,
            None,
        )
        .expect("get_session_detail stripped");
    let stripped_json = serde_json::to_value(&detail_stripped).unwrap();
    let stripped_mirror = stripped_json["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["relativeName"] == "native/secret.pb")
        .expect("stripped native mirror entry");
    assert_eq!(stripped_mirror["isNativeMirror"], true);
    assert_eq!(stripped_mirror["dlpRedacted"], true);
    assert_eq!(stripped_mirror["artifactKind"], "native_mirror");
    assert_eq!(stripped_mirror["dlpStatus"], "stripped_by_policy");

    // Verify P2-1: DlpAuditEventItem.id serializes as JSON string across BOTH query paths
    let dlp_for_session: Vec<DlpAuditEventItem> = engine
        .get_dlp_audit(Some(&stripped_ingested.session_id.to_string()), None, 20)
        .expect("get_dlp_audit session");
    assert!(!dlp_for_session.is_empty());
    let dlp_session_json = serde_json::to_value(&dlp_for_session[0]).unwrap();
    assert!(
        dlp_session_json["id"].is_string(),
        "DlpAuditEventItem.id must serialize as string, got: {dlp_session_json}"
    );

    let dlp_global: Vec<DlpAuditEventItem> = engine
        .get_dlp_audit(None, None, 20)
        .expect("get_dlp_audit global");
    assert!(!dlp_global.is_empty());
    let dlp_global_json = serde_json::to_value(&dlp_global[0]).unwrap();
    assert!(
        dlp_global_json["id"].is_string(),
        "Global DlpAuditEventItem.id must serialize as string, got: {dlp_global_json}"
    );
}

#[tokio::test]
async fn v2_manual_checkpoint_enqueues_head_advance_outbox_and_switch_branch_persists_config() {
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, OrgId, ProjectId};
    use huma_core::ingest::{ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn};
    use huma_core::model::{
        ArtifactKind, HwalEventPayload, ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType,
    };
    use huma_core::traits::DlpPolicy;
    use huma_core::wal::outbox_record_to_hwal_event;

    let tmp = TempDir::new().expect("tempdir");
    let fake_home = tmp.path().join("home");
    let huma_home = fake_home.join(".huma");
    let remote_dir = tmp.path().join("mode-a-remote");
    fs::create_dir_all(&fake_home).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();

    let env = AdapterEnv::with_home(&fake_home).with_macos(true);
    let paths = HumaPaths::from_home(huma_home);
    let engine = V2Engine::with_adapter_env(paths.clone(), env);
    engine
        .init_huma(None, Some("dev-cp-branch"), Some("Checkpoint Branch Mac"))
        .await
        .expect("init_huma");

    // Configure a local Mode A remote so we can verify end-to-end push of manual checkpoint outbox
    upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "local-cp".to_string(),
            mode: "add".to_string(),
            provider: "local".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .expect("upsert local Mode A remote");

    let proj_id = ProjectId::new("git-cpbranch00000001").unwrap();
    let (db, cas, clock) = engine.open_store().unwrap();
    let ingested = ingest_exported_session(
        &IngestRequest {
            org_id: OrgId::new("local").unwrap(),
            device_id: engine.resolve_device_id(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-cp-manual".to_string()),
            title: "Manual Checkpoint Outbox Test".to_string(),
            project_identity_override: Some(ProjectIdentity {
                project_id: proj_id.clone(),
                name: "cp-repo".to_string(),
                kind: ProjectKind::Git,
                root_path: None,
                git_root_commit: Some("7777777777777777777777777777777777777777".to_string()),
                git_remote_url: None,
                raw_git_remote_url: None,
                code_commit_sha: None,
                code_branch: None,
            }),
            created_at: "2026-12-03T14:10:00Z".to_string(),
            updated_at: "2026-12-03T14:10:05Z".to_string(),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "Seed turn before manual checkpoint".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-03T14:10:01Z".to_string(),
                metadata: None,
            }],
            artifacts: vec![IngestArtifact {
                relative_path: "design.md".to_string(),
                artifact_kind: ArtifactKind::User,
                bytes: b"# Checkpoint design artifact".to_vec(),
                mime_type: Some("text/markdown".to_string()),
            }],
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        &DefaultDlpScanner::new(),
        &DlpPolicy::enterprise_default(),
    )
    .expect("ingest seed session");

    // Push initial events so outbox for "local-cp" is completely drained before manual checkpoint
    let (_, initial_push) = push_remote(&paths, &engine, Some("local-cp"))
        .await
        .expect("initial push");
    assert!(initial_push.events_pushed >= 3);
    assert!(
        db.list_pending_outbox_events("local-cp", false, 100)
            .unwrap()
            .is_empty(),
        "outbox should be empty after initial push"
    );

    // 1. Trigger manual checkpoint (no live harness files exist -> runs `create_checkpoint_on_latest_head`)
    let cp = engine
        .create_checkpoint(
            Some("rc1-release"),
            Some("Manual RC1 checkpoint"),
            Some(proj_id.as_str()),
            Some(&ingested.session_id.to_string()),
        )
        .await
        .expect("create_checkpoint");
    let cp_sha = cp["commitSha"]
        .as_str()
        .expect("checkpoint commitSha")
        .to_string();

    // Assert a new pending `head_advance` outbox row was enqueued atomically with the checkpoint!
    let pending_after_cp = db
        .list_pending_outbox_events("local-cp", false, 100)
        .expect("list pending outbox after checkpoint");
    assert_eq!(
        pending_after_cp.len(),
        1,
        "manual checkpoint MUST enqueue exactly 1 HeadAdvance outbox row"
    );
    let hwal_ev = outbox_record_to_hwal_event(&pending_after_cp[0])
        .expect("decode outbox event")
        .expect("remote HWAL event");
    match hwal_ev.payload {
        HwalEventPayload::HeadAdvance {
            project_id,
            session_id,
            head_id,
            snapshot_hash,
            pack_hash,
            required_chunks,
            ..
        } => {
            assert_eq!(project_id, proj_id);
            assert_eq!(session_id, ingested.session_id);
            assert_eq!(head_id, ingested.head_id);
            assert_eq!(snapshot_hash.as_str(), cp_sha);
            assert!(
                cas.has_pack(pack_hash.as_str()),
                "checkpoint pack must exist in local CAS"
            );
            assert!(
                !required_chunks.is_empty(),
                "checkpoint HeadAdvance must preserve artifact required_chunks"
            );
        }
        other => panic!("expected HeadAdvance outbox event, got {other:?}"),
    }

    // Verify the enqueued checkpoint immediately syncs to the Mode A remote
    let (_, cp_push) = push_remote(&paths, &engine, Some("local-cp"))
        .await
        .expect("push manual checkpoint");
    assert_eq!(cp_push.events_pushed, 1);
    assert!(cp_push.packs_uploaded >= 1);

    // 2. Verify `switch_branch` persists `defaultBranch` in config.json and updates `list_refs`
    let switched = engine
        .switch_branch("release/v2-branch")
        .expect("switch_branch custom name");
    assert_eq!(switched["name"], "release/v2-branch");
    assert_eq!(switched["isCurrent"], true);
    assert_eq!(switched["commitSha"], cp_sha);

    let cfg_after_switch = crate::config::load_config(&paths).expect("load_config");
    assert_eq!(cfg_after_switch["defaultBranch"], "release/v2-branch");

    let refs = engine.list_refs().expect("list_refs after switch_branch");
    assert_eq!(refs.head_branch.as_deref(), Some("release/v2-branch"));
    assert!(refs
        .local_branches
        .iter()
        .any(|b| b.name == "release/v2-branch" && b.is_current));

    // Also verify switching directly to an existing head ID persists & produces zero duplicate refs
    let head_name = ingested.head_id.as_str();
    let switched_head = engine
        .switch_branch(head_name)
        .expect("switch_branch to head id");
    assert_eq!(switched_head["name"], head_name);
    assert_eq!(switched_head["commitSha"], cp_sha);
    let cfg_head = crate::config::load_config(&paths).expect("load_config after head switch");
    assert_eq!(cfg_head["defaultBranch"], head_name);
    let refs_head = engine.list_refs().expect("list_refs after head switch");
    let matching_refs: Vec<_> = refs_head
        .local_branches
        .iter()
        .filter(|b| b.name == head_name)
        .collect();
    assert_eq!(matching_refs.len(), 1, "head branch must not be duplicated");
    assert!(matching_refs[0].is_current);
}

// ---------------------------------------------------------------------------
// 19. v2.0.1 Fixes: macOS v2 Icon Cache Bust, Quota Cache, Single-Flight Guard & Live Progress
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[test]
fn macos_v2_icon_fingerprint_migration_deletes_dock_cache_and_refuses_symlink() {
    use crate::updater::{
        ensure_macos_bundle_icon_cache_fresh_for_bundle_with_options,
        refresh_macos_bundle_icon_cache_with_options,
    };
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().expect("tempdir");
    let app_bundle = tmp.path().join("Huma.app");
    let contents_res = app_bundle.join("Contents").join("Resources");
    fs::create_dir_all(&contents_res).unwrap();
    fs::write(app_bundle.join("Contents").join("Info.plist"), "<plist/>").unwrap();
    let icon_bytes = b"white-bg-black-huma-v201-icns";
    fs::write(contents_res.join("icon.icns"), icon_bytes).unwrap();

    let marker_dir = tmp.path().join("huma-home");
    fs::create_dir_all(&marker_dir).unwrap();
    let marker = marker_dir.join(".macos-icon-fingerprint");

    // Seed legacy v2.0.0 marker (no `v2:` prefix) for the exact same icon bytes
    let digest = hex::encode(Sha256::digest(icon_bytes));
    fs::write(&marker, format!("{}:{digest}\n", app_bundle.display())).unwrap();

    let dock_cache = tmp.path().join("com.apple.dock.iconcache");
    fs::write(&dock_cache, b"stale-dark-dock-cache").unwrap();
    assert!(dock_cache.is_file());

    let log_file = tmp.path().join("lsregister-v2.log");
    let fake_lsregister = tmp.path().join("fake-lsregister");
    fs::write(
        &fake_lsregister,
        format!("#!/bin/sh\nprintf 'run\\n' >> \"{}\"\n", log_file.display()),
    )
    .unwrap();
    fs::set_permissions(&fake_lsregister, fs::Permissions::from_mode(0o755)).unwrap();

    // 1. Legacy marker triggers one-time v2 migration refresh (restart_dock = false in test!)
    assert!(
        ensure_macos_bundle_icon_cache_fresh_for_bundle_with_options(
            &app_bundle,
            &marker,
            &fake_lsregister,
            Some(&dock_cache),
            false,
        ),
        "legacy marker without v2: prefix must trigger one-time migration refresh"
    );
    assert!(
        !dock_cache.exists(),
        "stale non-symlink com.apple.dock.iconcache must be deleted"
    );
    let updated_marker = fs::read_to_string(&marker).unwrap();
    assert_eq!(
        updated_marker.trim(),
        format!("v2:{}:{digest}", app_bundle.display())
    );

    // 2. Subsequent boot with matching v2: marker must skip refresh and leave recreated cache alone
    fs::write(&dock_cache, b"fresh-dock-cache").unwrap();
    assert!(
        !ensure_macos_bundle_icon_cache_fresh_for_bundle_with_options(
            &app_bundle,
            &marker,
            &fake_lsregister,
            Some(&dock_cache),
            false,
        ),
        "matching v2: marker must skip refresh on subsequent boots"
    );
    assert!(dock_cache.is_file(), "skipped boot must not remove dock cache");
    assert_eq!(fs::read_to_string(&log_file).unwrap().lines().count(), 1);

    // 3. Symlinked dock cache path must NEVER be deleted
    let innocent_target = tmp.path().join("do-not-delete.txt");
    fs::write(&innocent_target, b"keep-me").unwrap();
    let symlink_cache = tmp.path().join("symlink.iconcache");
    std::os::unix::fs::symlink(&innocent_target, &symlink_cache).unwrap();
    refresh_macos_bundle_icon_cache_with_options(
        &app_bundle,
        &fake_lsregister,
        Some(&symlink_cache),
        false,
    );
    assert!(
        symlink_cache.symlink_metadata().is_ok(),
        "symlink dock cache path must not be removed"
    );
    assert!(
        innocent_target.is_file(),
        "symlink target must remain untouched"
    );
}

#[tokio::test]
async fn persistent_quota_cache_hits_bypasses_and_invalidates_on_url_and_mutations() {
    use crate::remotes::{
        compact_remote, gc_remote, get_remote_quota_with_options, remove_remote_sync,
        set_remote_quota_sync, sync_remote_bidirectional_with_progress, upsert_remote_sync,
    };
    use huma_adapters::AdapterEnv;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let remote_dir = tmp.path().join("remote-store");
    let remote_dir_alt = tmp.path().join("remote-store-alt");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();
    fs::create_dir_all(&remote_dir_alt).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(
        paths.clone(),
        AdapterEnv::with_home(&home),
    ));
    engine
        .init_huma(None, Some("dev-quota-cache"), Some("Quota Cache Mac"))
        .await
        .expect("init_huma");

    upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "q-local".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .expect("upsert local remote");

    // Seed an object directly inside the local remote's v2/ layout
    let pack_dir = remote_dir.join("v2").join("objects").join("packs");
    fs::create_dir_all(&pack_dir).unwrap();
    fs::write(pack_dir.join("seed.hpack"), vec![b'a'; 1024]).unwrap();

    // 1. Cold miss probes live remote and writes ~/.huma/v2/quota-cache.json
    let first = get_remote_quota_with_options(&paths, Some("q-local".to_string()), false)
        .await
        .expect("cold quota probe");
    assert_eq!(first.from_cache, Some(false));
    assert!(first.cached_at.is_some());
    assert_eq!(first.total_used_bytes, 1024);
    assert!(
        paths.v2_quota_cache_path.is_file(),
        "quota-cache.json must be persisted at ~/.huma/v2/quota-cache.json"
    );

    // 2. Add another file directly on disk WITHOUT invalidating cache -> cached hit returns old size!
    fs::write(pack_dir.join("extra.hpack"), vec![b'b'; 2048]).unwrap();
    let second = get_remote_quota_with_options(&paths, Some("q-local".to_string()), false)
        .await
        .expect("cached quota hit");
    assert_eq!(second.from_cache, Some(true));
    assert_eq!(second.cached_at, first.cached_at);
    assert_eq!(
        second.total_used_bytes, 1024,
        "cache hit must return persisted quota without re-probing remote"
    );

    // 3. `force_refresh: true` bypasses cache and updates quota-cache.json
    let forced = get_remote_quota_with_options(&paths, Some("q-local".to_string()), true)
        .await
        .expect("force refresh quota");
    assert_eq!(forced.from_cache, Some(false));
    assert_eq!(forced.total_used_bytes, 3072);

    // 4. Changing remote URL (simulated by tampering stored URL in cache) forces cache miss
    let mut raw_cache: serde_json::Map<String, Value> =
        serde_json::from_str(&fs::read_to_string(&paths.v2_quota_cache_path).unwrap()).unwrap();
    raw_cache
        .get_mut("q-local")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .insert(
            "url".to_string(),
            Value::String(remote_dir_alt.to_string_lossy().into_owned()),
        );
    fs::write(
        &paths.v2_quota_cache_path,
        serde_json::to_string_pretty(&raw_cache).unwrap(),
    )
    .unwrap();
    let url_miss = get_remote_quota_with_options(&paths, Some("q-local".to_string()), false)
        .await
        .expect("url mismatch cache miss");
    assert_eq!(
        url_miss.from_cache,
        Some(false),
        "URL change must invalidate cached quota entry"
    );

    // 5. Mutation invalidations: set_remote_quota_sync
    set_remote_quota_sync(
        &paths,
        "q-local",
        &RemoteQuotaPolicy {
            preset: Some("unlimited".to_string()),
            ..Default::default()
        },
    )
    .expect("set_remote_quota_sync");
    let after_quota_edit =
        get_remote_quota_with_options(&paths, Some("q-local".to_string()), false)
            .await
            .expect("probe after set_remote_quota_sync");
    assert_eq!(after_quota_edit.from_cache, Some(false));

    // 6. Mutation invalidation: upsert_remote_sync (edit)
    upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "q-local".to_string(),
            mode: "edit".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            ..Default::default()
        },
    )
    .expect("edit remote");
    let after_upsert = get_remote_quota_with_options(&paths, Some("q-local".to_string()), false)
        .await
        .expect("probe after upsert_remote_sync");
    assert_eq!(after_upsert.from_cache, Some(false));

    // 7. compact_remote dry_run=true keeps cache; dry_run=false invalidates cache
    let _ = compact_remote(&paths, Some("q-local"), true, 1).await;
    let still_cached = get_remote_quota_with_options(&paths, Some("q-local".to_string()), false)
        .await
        .expect("dry_run compact preserves cache");
    assert_eq!(still_cached.from_cache, Some(true));

    let _ = compact_remote(&paths, Some("q-local"), false, 1).await;
    let after_compact = get_remote_quota_with_options(&paths, Some("q-local".to_string()), false)
        .await
        .expect("real compact invalidates cache");
    assert_eq!(after_compact.from_cache, Some(false));

    // 8. gc_remote dry_run=true keeps cache; dry_run=false invalidates cache
    let _ = gc_remote(&paths, Some("q-local"), true, 7, true, true).await;
    let still_cached_gc =
        get_remote_quota_with_options(&paths, Some("q-local".to_string()), false)
            .await
            .expect("dry_run gc preserves cache");
    assert_eq!(still_cached_gc.from_cache, Some(true));

    let _ = gc_remote(&paths, Some("q-local"), false, 7, true, true).await;
    let after_gc = get_remote_quota_with_options(&paths, Some("q-local".to_string()), false)
        .await
        .expect("real gc invalidates cache");
    assert_eq!(after_gc.from_cache, Some(false));

    // 9. sync_remote_bidirectional invalidates cache on completion
    let outcome = sync_remote_bidirectional_with_progress(&paths, &engine, Some("q-local"), None)
        .await
        .expect("bidirectional sync");
    assert!(!outcome.already_in_progress());
    let after_sync = get_remote_quota_with_options(&paths, Some("q-local".to_string()), false)
        .await
        .expect("probe after sync");
    assert_eq!(after_sync.from_cache, Some(false));

    // 10. remove_remote_sync removes entry from quota-cache.json
    remove_remote_sync(&paths, "q-local").expect("remove remote");
    let final_cache: Value =
        serde_json::from_str(&fs::read_to_string(&paths.v2_quota_cache_path).unwrap()).unwrap();
    assert!(
        final_cache.get("q-local").is_none(),
        "removing remote must delete its entry from quota-cache.json"
    );
}

#[tokio::test]
async fn single_flight_remote_sync_guard_blocks_same_remote_and_allows_independent_remotes() {
    use crate::remotes::{
        is_remote_sync_in_flight, remote_sync_lock_key, sync_remote_bidirectional_with_progress,
        upsert_remote_sync, RemoteSyncGuard,
    };
    use huma_adapters::AdapterEnv;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let dir_a = tmp.path().join("remote-a");
    let dir_b = tmp.path().join("remote-b");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(
        paths.clone(),
        AdapterEnv::with_home(&home),
    ));
    engine
        .init_huma(None, Some("dev-single-flight"), Some("SingleFlight Mac"))
        .await
        .expect("init_huma");

    upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "remote-a".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: dir_a.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .expect("add remote-a");
    upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "remote-b".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: dir_b.to_string_lossy().into_owned(),
            set_as_default: Some(false),
            ..Default::default()
        },
    )
    .expect("add remote-b");

    let sync_service = Arc::new(SyncService::new(paths.clone(), Arc::clone(&engine)));

    // Hold lock on remote-a
    let guard_a = RemoteSyncGuard::try_acquire(remote_sync_lock_key(&paths, "remote-a"))
        .expect("acquire remote-a guard");
    assert!(is_remote_sync_in_flight(&paths, "remote-a"));
    assert!(!is_remote_sync_in_flight(&paths, "remote-b"));

    // Second acquire for remote-a fails immediately
    assert!(
        RemoteSyncGuard::try_acquire(remote_sync_lock_key(&paths, "remote-a")).is_none(),
        "concurrent acquire for same remote must fail"
    );

    // Concurrent manual sync on remote-a returns alreadyInProgress: true immediately!
    let outcome_a = sync_remote_bidirectional_with_progress(&paths, &engine, Some("remote-a"), None)
        .await
        .expect("guarded sync on locked remote-a");
    assert!(outcome_a.already_in_progress());
    let json_a = outcome_a.to_json(None);
    assert_eq!(json_a["alreadyInProgress"], Value::Bool(true));
    assert_eq!(json_a["remote"], Value::String("remote-a".to_string()));

    // SyncService::sync_now for remote-a also returns alreadyInProgress: true in 0ms
    let daemon_res = sync_service
        .sync_now(Some("remote-a".to_string()), Some(true))
        .await
        .expect("sync_now on locked remote-a");
    assert_eq!(daemon_res.already_in_progress, Some(true));
    assert!(!daemon_res.triggered);

    // Independent remote-b is NOT blocked while remote-a is locked!
    let outcome_b = sync_remote_bidirectional_with_progress(&paths, &engine, Some("remote-b"), None)
        .await
        .expect("sync on independent remote-b must succeed");
    assert!(!outcome_b.already_in_progress());
    let json_b = outcome_b.to_json(None);
    assert_eq!(json_b["alreadyInProgress"], Value::Bool(false));
    assert_eq!(json_b["remote"], Value::String("remote-b".to_string()));

    // Dropping guard_a releases the lock
    drop(guard_a);
    assert!(!is_remote_sync_in_flight(&paths, "remote-a"));
    let outcome_a_after =
        sync_remote_bidirectional_with_progress(&paths, &engine, Some("remote-a"), None)
            .await
            .expect("sync on remote-a after guard release");
    assert!(!outcome_a_after.already_in_progress());

    // RAII Drop safety: panic while holding guard MUST still release the lock!
    let panic_key = remote_sync_lock_key(&paths, "remote-a");
    let panic_res = std::panic::catch_unwind(move || {
        let _g = RemoteSyncGuard::try_acquire(panic_key).expect("acquire before panic");
        panic!("simulated task panic while syncing");
    });
    assert!(panic_res.is_err());
    assert!(
        !is_remote_sync_in_flight(&paths, "remote-a"),
        "RAII guard must release lock on panic"
    );
}

#[tokio::test]
async fn upload_progress_report_and_daemon_state_json_match_typescript_contract() {
    use crate::types::{GitSyncResult, UploadProgressReport};
    use huma_adapters::AdapterEnv;
    use huma_storage::mode_a::{BidirectionalSyncReport, PushProgress};
    use std::sync::Mutex as StdMutex;

    // 1. Exact camelCase serialization of UploadProgressReport matching apps/desktop/src/lib/types.ts
    let progress = UploadProgressReport::from(PushProgress {
        remote_name: "gdrive".to_string(),
        stage: "uploading".to_string(),
        completed_objects: 16,
        total_objects: 64,
        completed_bytes: 4_194_304,
        total_bytes: 16_777_216,
        completed_events: 10,
        total_events: 40,
        wave_index: 2,
        total_waves: 4,
        detail: Some("Uploading wave 2/4 (16 objects)".to_string()),
    });
    let progress_json = serde_json::to_value(&progress).expect("serialize UploadProgressReport");
    assert_eq!(progress_json["remoteName"], "gdrive");
    assert_eq!(progress_json["stage"], "uploading");
    assert_eq!(progress_json["completedObjects"], 16);
    assert_eq!(progress_json["totalObjects"], 64);
    assert_eq!(progress_json["completedBytes"], 4_194_304);
    assert_eq!(progress_json["totalBytes"], 16_777_216);
    assert_eq!(progress_json["completedEvents"], 10);
    assert_eq!(progress_json["totalEvents"], 40);
    assert_eq!(progress_json["waveIndex"], 2);
    assert_eq!(progress_json["totalWaves"], 4);
    assert_eq!(progress_json["detail"], "Uploading wave 2/4 (16 objects)");

    // Exact camelCase serialization of GitSyncResult
    let git_sync_dto = GitSyncResult {
        remote: "gdrive".to_string(),
        branch: "v2".to_string(),
        pulled: false,
        pushed: false,
        diverged: false,
        already_in_progress: Some(true),
        message: Some("Sync already in progress".to_string()),
        local_snapshot: None,
    };
    let git_sync_json = serde_json::to_value(&git_sync_dto).expect("serialize GitSyncResult");
    assert_eq!(git_sync_json["alreadyInProgress"], Value::Bool(true));

    // 2. Live SyncService progress streaming + DaemonState JSON contract + error cleanup
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(
        paths.clone(),
        AdapterEnv::with_home(&home),
    ));
    engine
        .init_huma(None, Some("dev-progress"), Some("Progress Mac"))
        .await
        .expect("init_huma");

    let sync_service = Arc::new(SyncService::new(paths.clone(), Arc::clone(&engine)));
    let events: Arc<StdMutex<Vec<crate::types::DaemonStatusReport>>> =
        Arc::new(StdMutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    sync_service.set_state_change_callback(Arc::new(move |rep| {
        events_cb.lock().unwrap().push(rep);
    }));

    let gen = sync_service.set_manual_remote_uploading("gdrive").await;
    let cb = sync_service.make_upload_progress_callback("gdrive".to_string(), gen);

    // Emit preparing -> uploading (wave 1) -> duplicate rapid intra-wave (throttled) -> committing (wave 1)
    cb(PushProgress {
        remote_name: "gdrive".to_string(),
        stage: "preparing".to_string(),
        completed_objects: 0,
        total_objects: 32,
        completed_bytes: 0,
        total_bytes: 1_000_000,
        completed_events: 0,
        total_events: 10,
        wave_index: 0,
        total_waves: 2,
        detail: Some("Prepared 2 waves".to_string()),
    });
    cb(PushProgress {
        remote_name: "gdrive".to_string(),
        stage: "uploading".to_string(),
        completed_objects: 0,
        total_objects: 32,
        completed_bytes: 0,
        total_bytes: 1_000_000,
        completed_events: 0,
        total_events: 10,
        wave_index: 1,
        total_waves: 2,
        detail: Some("Uploading wave 1/2".to_string()),
    });
    let count_before_dup = events.lock().unwrap().len();
    cb(PushProgress {
        remote_name: "gdrive".to_string(),
        stage: "uploading".to_string(),
        completed_objects: 0,
        total_objects: 32,
        completed_bytes: 0,
        total_bytes: 1_000_000,
        completed_events: 0,
        total_events: 10,
        wave_index: 1,
        total_waves: 2,
        detail: Some("Uploading wave 1/2".to_string()),
    });
    assert_eq!(
        events.lock().unwrap().len(),
        count_before_dup,
        "identical intra-wave progress within 300ms throttle window must be deduplicated"
    );

    let live_status = sync_service.status().await;
    let live_state = live_status.state.expect("daemon state");
    assert_eq!(live_state["phase"], "uploading");
    assert_eq!(live_state["activeRemote"], "gdrive");
    assert_eq!(live_state["uploadProgress"]["remoteName"], "gdrive");
    assert_eq!(live_state["uploadProgress"]["stage"], "uploading");
    assert_eq!(live_state["uploadProgress"]["waveIndex"], 1);
    assert_eq!(live_state["uploadProgress"]["totalWaves"], 2);

    // Finish cleanly -> uploadProgress and activeRemote cleared
    sync_service
        .finish_manual_remote_sync("gdrive", Ok(&BidirectionalSyncReport::default()))
        .await;
    let done_state = sync_service.status().await.state.expect("done state");
    assert!(done_state["uploadProgress"].is_null());
    assert!(done_state["activeRemote"].is_null());
    assert!(done_state["lastError"].is_null());
    assert_eq!(done_state["lastSync"]["remoteName"], "gdrive");

    // Finish with ANSI-polluted error -> uploadProgress cleared & clean human-readable error stored
    let _gen2 = sync_service.set_manual_remote_uploading("gdrive").await;
    let err = IpcError::new(
        "NETWORK_ERROR",
        "\x1b[31mFailed to copy: oauth2: token expired\x1b[0m",
    );
    sync_service
        .finish_manual_remote_sync("gdrive", Err(&err))
        .await;
    let err_state = sync_service.status().await.state.expect("err state");
    assert_eq!(err_state["phase"], "error");
    assert!(err_state["uploadProgress"].is_null());
    assert!(err_state["activeRemote"].is_null());
    assert_eq!(
        err_state["lastError"],
        "Failed to copy: oauth2: token expired"
    );
}

// ---------------------------------------------------------------------------
// 35. v2.1.0 — Popover Pinning, Local Storage Coalescing & Boot Auto-Heal,
//     Activity Heatmap SQLite Aggregation & Packfile Quota Serialization
// ---------------------------------------------------------------------------

#[test]
fn set_popover_pinned_toggles_state_and_controls_blur_dismiss() {
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrd};

    let pinned = AtomicBool::new(false);
    assert!(!pinned.load(AtomicOrd::SeqCst));
    assert!(should_hide_popover_on_blur(true, false));
    assert!(!should_hide_popover_on_blur(false, false));

    let res_on = apply_popover_pinned(&pinned, true);
    assert!(res_on.pinned);
    assert!(pinned.load(AtomicOrd::SeqCst));
    assert_eq!(serde_json::to_value(&res_on).unwrap(), json!({ "pinned": true }));
    assert!(
        !should_hide_popover_on_blur(true, pinned.load(AtomicOrd::SeqCst)),
        "blur MUST NOT hide popover while pinned"
    );

    let res_off = apply_popover_pinned(&pinned, false);
    assert!(!res_off.pinned);
    assert!(!pinned.load(AtomicOrd::SeqCst));
    assert_eq!(serde_json::to_value(&res_off).unwrap(), json!({ "pinned": false }));
    assert!(
        should_hide_popover_on_blur(true, pinned.load(AtomicOrd::SeqCst)),
        "blur MUST hide popover once unpinned"
    );
}

#[tokio::test]
async fn compact_local_storage_dry_run_live_and_v210_boot_auto_heal() {
    use huma_core::cas::pack_entry_for_snapshot;
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::hash::{hash_snapshot, SnapshotHashInput};
    use huma_core::ids::{HarnessId, ProjectId};
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{
        HwalEvent, HwalEventPayload, ProjectKind, SnapshotKind, SnapshotObject, TurnRole,
        TurnStatus, TurnType,
    };
    use huma_core::traits::{CasStore, DlpPolicy};
    use huma_core::wal::hwal_event_to_outbox_record;
    use uuid::Uuid;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home))
        .with_min_orphan_age_secs(0);
    engine
        .init_huma(None, Some("dev-coalesce"), Some("Coalesce Mac"))
        .await
        .expect("init_huma");

    let (db, cas, clock) = engine.open_store().expect("open_store");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    let proj = ProjectIdentity {
        project_id: ProjectId::new("git-abcdef1234567890").unwrap(),
        name: "huma-v210".to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("abcdef1234567890abcdef1234567890abcdef12".to_string()),
        git_remote_url: Some("github.com/langchou/huma".to_string()),
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: None,
    };

    // Ingest a real session with 2 turns so turns are guaranteed preserved
    let ingested = ingest_exported_session(
        &IngestRequest {
            device_id: "dev-coalesce".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-autoheal".to_string()),
            title: "Plan C Auto-Heal Session".to_string(),
            project_identity_override: Some(proj),
            created_at: "2026-12-03T10:00:00Z".to_string(),
            updated_at: "2026-12-03T10:05:00Z".to_string(),
            turns: vec![
                IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "Implement HPAK1 packfiles".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: Some("claude-sonnet".to_string()),
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-03T10:00:00Z".to_string(),
                    metadata: None,
                },
                IngestTurn {
                    step_index: Some(1),
                    role: TurnRole::Assistant,
                    turn_type: TurnType::Message,
                    content: "Done implementing HPAK1 packfiles.".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: Some("claude-sonnet".to_string()),
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-03T10:05:00Z".to_string(),
                    metadata: None,
                },
            ],
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        &dlp,
        &policy,
    )
    .expect("initial ingest");

    // Simulate legacy v2.0.x phantom duplicate Auto snapshots (5 identical 0-turn snapshots + outbox rows)
    let mut head = db
        .get_head(ingested.session_id, &ingested.head_id)
        .unwrap()
        .expect("head exists");
    let mut parent_hash = head.head_snapshot_hash.clone();
    for i in 0..5u32 {
        let created_at = format!("2026-12-03T11:0{i}:00Z");
        let hlc = clock.tick();
        let snap_hash = hash_snapshot(&SnapshotHashInput {
            session_id: ingested.session_id,
            head_id: head.head_id.clone(),
            parent_snapshot_hash: parent_hash.clone(),
            tip_turn_hash: head.tip_turn_hash.clone(),
            snapshot_kind: SnapshotKind::Auto,
            checkpoint_name: None,
            context_blob_sha256: None,
            artifacts: Vec::new(),
            created_at: created_at.clone(),
        })
        .unwrap();
        let mut snap = SnapshotObject {
            snapshot_hash: snap_hash.clone(),
            session_id: ingested.session_id,
            head_id: head.head_id.clone(),
            parent_snapshot_hash: parent_hash.clone(),
            tip_turn_hash: head.tip_turn_hash.clone(),
            snapshot_kind: SnapshotKind::Auto,
            checkpoint_name: None,
            context_blob_sha256: None,
            artifacts: Vec::new(),
            pack_hash: None,
            created_at: created_at.clone(),
            hlc,
        };
        let entry = pack_entry_for_snapshot(&snap).unwrap();
        let receipt = CasStore::write_pack(&*cas, &[entry]).unwrap();
        snap.pack_hash = Some(receipt.pack_hash.clone());
        let ev = HwalEvent {
            event_id: Uuid::now_v7(),
            hlc,
            payload: HwalEventPayload::HeadAdvance {
                project_id: ProjectId::new("git-abcdef1234567890").unwrap(),
                session_id: ingested.session_id,
                head_id: head.head_id.clone(),
                harness: HarnessId::ClaudeCode,
                source_conversation_id: head.source_conversation_id.clone(),
                snapshot_hash: snap_hash.clone(),
                tip_turn_hash: head.tip_turn_hash.clone(),
                pack_hash: receipt.pack_hash.clone(),
                required_chunks: Vec::new(),
                turn_blob_chunks: Vec::new(),
                forked_from: None,
            },
        };
        let outbox = hwal_event_to_outbox_record(&ev, &created_at).unwrap();
        head.head_snapshot_hash = Some(snap_hash.clone());
        head.updated_hlc = hlc;
        db.with_immediate_tx(|tx| {
            tx.insert_snapshot(&snap)?;
            tx.upsert_head(&head)?;
            tx.enqueue_outbox_event(&outbox)?;
            Ok(())
        })
        .unwrap();
        parent_hash = Some(snap_hash);
    }

    // 1. Dry-run compact_local_storage reports duplicates & camelCase JSON without modifying DB
    let dry = engine
        .compact_local_storage(true, 24, true)
        .expect("dry-run compact_local_storage");
    assert!(dry.dry_run);
    assert!(
        dry.snapshots_removed >= 4,
        "dry-run should detect identical phantom Auto snapshots, got {dry:?}"
    );
    assert_eq!(dry.identical_snapshots_removed, dry.snapshots_removed);
    assert!(dry.outbox_events_pruned >= 4);
    assert!(dry.orphan_packs_removed >= 4);
    assert!(dry.bytes_reclaimed > 0);

    let dry_json = serde_json::to_value(&dry).expect("serialize LocalCoalesceResult");
    assert_eq!(dry_json["dryRun"], Value::Bool(true));
    assert_eq!(dry_json["snapshotsRemoved"], json!(dry.snapshots_removed));
    assert_eq!(
        dry_json["identicalSnapshotsRemoved"],
        json!(dry.identical_snapshots_removed)
    );
    assert_eq!(
        dry_json["outboxEventsPruned"],
        json!(dry.outbox_events_pruned)
    );
    assert_eq!(
        dry_json["orphanPacksRemoved"],
        json!(dry.orphan_packs_removed)
    );
    assert_eq!(
        dry_json["orphanChunksRemoved"],
        json!(dry.orphan_chunks_removed)
    );
    assert_eq!(dry_json["bytesReclaimed"], json!(dry.bytes_reclaimed));

    // 2. One-time v2.1.1 boot auto-heal executes cleanly (even if prior .coalesced-v210 exists!),
    //    logs [auto-heal v2.1.1] to sync.log, and writes .coalesced-v211.
    fs::write(&paths.v2_coalesced_v210_marker_path, "{}").expect("seed legacy v2.1.0 marker");
    let v211_marker = paths.v2_home.join(".coalesced-v211");
    assert!(!v211_marker.exists());
    let healed = engine
        .run_v210_boot_auto_heal_if_needed()
        .expect("boot auto-heal")
        .expect("v2.1.1 auto-heal must run once even when legacy .coalesced-v210 is present");
    assert!(!healed.dry_run);
    assert_eq!(healed.snapshots_removed, dry.snapshots_removed);
    assert_eq!(healed.outbox_events_pruned, dry.outbox_events_pruned);
    assert!(v211_marker.is_file());
    let sync_log = fs::read_to_string(&paths.v2_sync_log_path).expect("read sync.log");
    assert!(
        sync_log.contains("[auto-heal v2.1.1]"),
        "boot auto-heal must log reclaimed stats under [auto-heal v2.1.1] to sync.log"
    );

    // 3. Second boot auto-heal skips cleanly because .coalesced-v211 exists
    let second_boot = engine
        .run_v210_boot_auto_heal_if_needed()
        .expect("second boot auto-heal");
    assert!(
        second_boot.is_none(),
        "marker ~/.huma/v2/.coalesced-v211 must prevent re-running boot auto-heal"
    );

    // 4. Live compact_local_storage is now idempotent (0 more snapshots to remove) & 100% turns preserved!
    let live_after = engine
        .compact_local_storage(false, 24, true)
        .expect("live compact_local_storage after heal");
    assert!(!live_after.dry_run);
    assert_eq!(live_after.snapshots_removed, 0);
    let surviving_turns = db.list_turns_for_session(ingested.session_id).unwrap();
    assert_eq!(
        surviving_turns.len(),
        2,
        "coalescing MUST NEVER delete any conversation turns"
    );

    // 5. v2.1.3 boot self-heal STILL runs even when `.coalesced-v211` already exists and rebuilds
    //    a missing local `.hpack` referenced by a pending `head_advance` outbox event.
    let pending_pack_path = cas.pack_path(ingested.pack_hash.as_str()).unwrap();
    assert!(pending_pack_path.is_file());
    fs::remove_file(&pending_pack_path).expect("simulate missing pending .hpack");
    assert!(!pending_pack_path.exists());

    let third_boot = engine
        .run_v210_boot_auto_heal_if_needed()
        .expect("v2.1.3 boot self-heal after .coalesced-v211 exists");
    assert!(
        third_boot.is_none(),
        "coalesce remains skipped when .coalesced-v211 exists"
    );
    let repaired_turns = db.list_turns_for_session(ingested.session_id).unwrap();
    assert_eq!(repaired_turns.len(), 2);
    let repaired_pack_hash = repaired_turns[0].pack_hash.as_ref().expect("rebuilt pack_hash");
    assert!(
        cas.pack_path(repaired_pack_hash.as_str()).unwrap().is_file(),
        "rebuilt .hpack must exist on disk after v2.1.3 boot self-heal"
    );
    let sync_log_after = fs::read_to_string(&paths.v2_sync_log_path).expect("read sync.log");
    assert!(
        sync_log_after.contains("[auto-heal v2.1.3] repaired missing local packs:"),
        "boot auto-heal must log [auto-heal v2.1.3] repair summary to sync.log, got:\n{sync_log_after}"
    );
}

#[tokio::test]
async fn get_activity_heatmap_all_harnesses_filter_zero_turn_fallback_and_camel_case_json() {
    use chrono::{Duration as ChronoDuration, Local, TimeZone};
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::hlc::Hlc;
    use huma_core::ids::{HarnessId, OrgId, ProjectId, SessionId};
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{
        ProjectKind, Session, SessionVisibility, SnapshotKind, TurnRole, TurnStatus, TurnType,
    };
    use huma_core::traits::DlpPolicy;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));

    // Before DB exists -> returns dense zero-filled default 182-day report cleanly
    let pre_init = engine
        .get_activity_heatmap(None, None)
        .expect("pre-init heatmap");
    assert_eq!(pre_init.days.len(), 182);
    assert_eq!(pre_init.total_sessions, 0);
    assert_eq!(pre_init.total_turns, 0);

    engine
        .init_huma(None, Some("dev-heatmap"), Some("Heatmap Mac"))
        .await
        .expect("init_huma");
    let (db, cas, clock) = engine.open_store().expect("open_store");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    let proj = ProjectIdentity {
        project_id: ProjectId::new("git-9988776655443322").unwrap(),
        name: "heatmap-repo".to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("9988776655443322998877665544332299887766".to_string()),
        git_remote_url: Some("github.com/langchou/heatmap".to_string()),
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: None,
    };

    // Helper: local noon RFC3339 UTC timestamp for `today - offset_days` (immune to midnight/DST edges)
    let today_local = Local::now().date_naive();
    let local_noon_iso = |days_ago: i64| -> (String, u64) {
        let d = today_local - ChronoDuration::days(days_ago);
        let naive_dt = d.and_hms_opt(12, 0, 0).unwrap();
        let dt_local = Local
            .from_local_datetime(&naive_dt)
            .earliest()
            .expect("local noon");
        let dt_utc = dt_local.to_utc();
        (dt_utc.to_rfc3339(), dt_utc.timestamp_millis().max(1) as u64)
    };

    let (ts_today, _) = local_noon_iso(0);
    let (ts_5d_ago, _) = local_noon_iso(5);
    let (ts_45d_ago, _) = local_noon_iso(45);
    let (ts_2d_ago, ms_2d_ago) = local_noon_iso(2);

    // Session 1 (claude-code): 2 turns today + 1 turn 5 days ago + 1 turn 45 days ago
    ingest_exported_session(
        &IngestRequest {
            device_id: "dev-heatmap".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-claude-1".to_string()),
            title: "Claude Multi-Day Session".to_string(),
            project_identity_override: Some(proj.clone()),
            created_at: ts_45d_ago.clone(),
            updated_at: ts_today.clone(),
            turns: vec![
                IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "45 days ago prompt".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: ts_45d_ago.clone(),
                    metadata: None,
                },
                IngestTurn {
                    step_index: Some(1),
                    role: TurnRole::Assistant,
                    turn_type: TurnType::Message,
                    content: "5 days ago reply".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: ts_5d_ago.clone(),
                    metadata: None,
                },
                IngestTurn {
                    step_index: Some(2),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "Today turn one".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: ts_today.clone(),
                    metadata: None,
                },
                IngestTurn {
                    step_index: Some(3),
                    role: TurnRole::Assistant,
                    turn_type: TurnType::Message,
                    content: "Today turn two with extra bytes".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: ts_today.clone(),
                    metadata: None,
                },
            ],
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        &dlp,
        &policy,
    )
    .expect("ingest claude session");

    // Session 2 (codex): 3 turns 5 days ago
    ingest_exported_session(
        &IngestRequest {
            device_id: "dev-heatmap".to_string(),
            harness: HarnessId::Codex,
            conversation_id: Some("conv-codex-1".to_string()),
            title: "Codex Session".to_string(),
            project_identity_override: Some(proj.clone()),
            created_at: ts_5d_ago.clone(),
            updated_at: ts_5d_ago.clone(),
            turns: (0..3u64)
                .map(|i| IngestTurn {
                    step_index: Some(i),
                    role: if i % 2 == 0 {
                        TurnRole::User
                    } else {
                        TurnRole::Assistant
                    },
                    turn_type: TurnType::Message,
                    content: format!("Codex message #{i}"),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: ts_5d_ago.clone(),
                    metadata: None,
                })
                .collect(),
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        &dlp,
        &policy,
    )
    .expect("ingest codex session");

    // Session 3 (codex): 0 turns, updated 2 days ago (verifies session fallback!)
    let zero_turn_hlc = Hlc::new(ms_2d_ago, 0, Hlc::node_id_from_device("dev-heatmap")).unwrap();
    db.upsert_session(&Session {
        session_id: SessionId::new_random_v7(),
        org_id: OrgId::local(),
        project_id: proj.project_id.clone(),
        display_slug: "codex-empty-session".to_string(),
        title: "Codex Empty Session".to_string(),
        title_hlc: zero_turn_hlc,
        origin_harness: HarnessId::Codex,
        origin_conversation_id: Some("conv-codex-empty".to_string()),
        origin_device_id: "dev-heatmap".to_string(),
        visibility: SessionVisibility::Private,
        visibility_hlc: zero_turn_hlc,
        archived: false,
        archived_hlc: zero_turn_hlc,
        created_at: ts_2d_ago.clone(),
        updated_hlc: zero_turn_hlc,
    })
    .expect("insert 0-turn session");

    // 1. All harnesses (default 182 days)
    let started = Instant::now();
    let all_rep = engine
        .get_activity_heatmap(None, None)
        .expect("get_activity_heatmap all");
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "heatmap query should execute quickly"
    );
    assert_eq!(all_rep.harness, None);
    assert_eq!(all_rep.days.len(), 182);
    assert_eq!(
        all_rep.days.last().unwrap().date,
        today_local.format("%Y-%m-%d").to_string()
    );
    assert_eq!(all_rep.today_sessions, 1);
    assert_eq!(all_rep.today_turns, 2);
    assert_eq!(all_rep.total_sessions, 3);
    assert_eq!(all_rep.total_turns, 7);
    // Distinct sessions in last 30d: claude-1 (today + 5d ago) + codex-1 (5d ago) + codex-empty (2d ago) = 3
    assert_eq!(all_rep.last_30d_sessions, 3);
    // Turns in last 30d: 2 (today) + 1 (claude 5d ago) + 3 (codex 5d ago) = 6 (45d ago excluded!)
    assert_eq!(all_rep.last_30d_turns, 6);
    // Active days in last 30d: today + 2d ago (0-turn session!) + 5d ago = 3
    assert_eq!(all_rep.active_days_30d, 3);
    // Peak daily turns: 5d ago had 1 + 3 = 4 turns
    assert_eq!(all_rep.peak_daily_turns, 4);
    assert!(all_rep.days.last().unwrap().bytes > 0);

    // Verify exact camelCase JSON contract keys (`#112`)
    let val = serde_json::to_value(&all_rep).expect("serialize ActivityHeatmapReport");
    assert!(val["harness"].is_null());
    assert_eq!(val["todaySessions"], 1);
    assert_eq!(val["todayTurns"], 2);
    assert_eq!(val["last30dSessions"], 3);
    assert_eq!(val["last30dTurns"], 6);
    assert_eq!(val["totalSessions"], 3);
    assert_eq!(val["totalTurns"], 7);
    assert_eq!(val["activeDays30d"], 3);
    assert_eq!(val["peakDailyTurns"], 4);

    // 2. Harness filter (`claude-code`) & days clamping (`days = 2` -> 7, `days = 999` -> 365)
    let claude_rep = engine
        .get_activity_heatmap(Some("claude-code"), Some(2))
        .expect("get_activity_heatmap claude-code");
    assert_eq!(claude_rep.harness.as_deref(), Some("claude-code"));
    assert_eq!(claude_rep.days.len(), 7, "days < 7 must clamp to 7");
    assert_eq!(claude_rep.total_sessions, 1);
    assert_eq!(claude_rep.total_turns, 4);
    assert_eq!(claude_rep.today_sessions, 1);
    assert_eq!(claude_rep.today_turns, 2);
    assert_eq!(claude_rep.last_30d_sessions, 1);
    assert_eq!(claude_rep.last_30d_turns, 3);
    assert_eq!(claude_rep.active_days_30d, 2);

    let codex_rep = engine
        .get_activity_heatmap(Some("codex"), Some(999))
        .expect("get_activity_heatmap codex");
    assert_eq!(codex_rep.harness.as_deref(), Some("codex"));
    assert_eq!(codex_rep.days.len(), 365, "days > 365 must clamp to 365");
    assert_eq!(codex_rep.total_sessions, 2);
    assert_eq!(codex_rep.total_turns, 3);
    assert_eq!(codex_rep.today_sessions, 0);
    assert_eq!(codex_rep.today_turns, 0);
    assert_eq!(codex_rep.last_30d_sessions, 2);
    assert_eq!(codex_rep.last_30d_turns, 3);
    assert_eq!(codex_rep.active_days_30d, 2);
}

#[tokio::test]
async fn remote_quota_report_packfiles_bytes_and_count_live_and_json() {
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, ProjectId};
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType};
    use huma_core::traits::DlpPolicy;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let remote_dir = tmp.path().join("remote-packfiles");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-hpak"), Some("Packfile Mac"))
        .await
        .expect("init_huma");

    upsert_remote(
        &paths,
        UpsertRemoteParams {
            name: "origin".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect("upsert local remote");

    let (db, cas, clock) = engine.open_store().expect("open_store");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();
    let proj = ProjectIdentity {
        project_id: ProjectId::new("git-1234567890abcdef").unwrap(),
        name: "packfile-proj".to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("1234567890abcdef1234567890abcdef12345678".to_string()),
        git_remote_url: Some("github.com/langchou/packfile-proj".to_string()),
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: None,
    };

    ingest_exported_session(
        &IngestRequest {
            device_id: "dev-hpak".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-hpak-1".to_string()),
            title: "Packfile Push Test".to_string(),
            project_identity_override: Some(proj),
            created_at: "2026-12-04T09:00:00Z".to_string(),
            updated_at: "2026-12-04T09:01:00Z".to_string(),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "Verify HPAK1 packfile push & quota breakdown.".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-04T09:00:00Z".to_string(),
                metadata: None,
            }],
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        &dlp,
        &policy,
    )
    .expect("ingest session");

    // Mode A push uses PushOptions::new (use_packfiles: true) -> creates .hpak under v2/packfiles/
    let (_remote_name, push_rep) = push_remote(&paths, &engine, Some("origin"))
        .await
        .expect("push_remote with packfiles");
    assert!(push_rep.events_pushed >= 1);

    let quota = get_remote_quota(&paths, Some("origin".to_string()))
        .await
        .expect("get_remote_quota");
    assert!(
        quota.packfile_count.unwrap_or(0) >= 1,
        "Mode A default push MUST produce >= 1 HPAK1 packfile, got {quota:?}"
    );
    assert!(
        quota.packfiles_bytes.unwrap_or(0) > 0,
        "packfilesBytes MUST be > 0 after Mode A packfile push"
    );
    assert_eq!(
        quota.packs_bytes,
        Some(0),
        "default Plan C push should not emit loose v2/objects/packs files"
    );
    assert!(quota.total_used_bytes >= quota.packfiles_bytes.unwrap());

    // Exact camelCase JSON serialization round-trip for packfilesBytes & packfileCount
    let val = serde_json::to_value(&quota).expect("serialize RemoteQuotaReport");
    assert_eq!(val["packfileCount"], json!(quota.packfile_count.unwrap()));
    assert_eq!(val["packfilesBytes"], json!(quota.packfiles_bytes.unwrap()));
    let roundtrip: RemoteQuotaReport =
        serde_json::from_value(val).expect("deserialize RemoteQuotaReport");
    assert_eq!(roundtrip.packfile_count, quota.packfile_count);
    assert_eq!(roundtrip.packfiles_bytes, quota.packfiles_bytes);
}

// ---------------------------------------------------------------------------
// 36. v2.1.1 — SyncService Startup Pending Seeding, Fast Catch-Up Push,
//     Quota Cache Invalidation & DaemonState pendingUploadSessions Contract
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sync_service_start_seeds_pending_outbox_and_runs_fast_catchup_push() {
    use crate::remotes::{get_remote_quota_with_options, upsert_remote, UpsertRemoteParams};
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, ProjectId};
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType};
    use huma_core::traits::DlpPolicy;
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let remote_dir = tmp.path().join("remote-catchup");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(
        paths.clone(),
        AdapterEnv::with_home(&home),
    ));
    engine
        .init_huma(None, Some("dev-startup-seed"), Some("Startup Seed Mac"))
        .await
        .expect("init_huma");

    upsert_remote(
        &paths,
        UpsertRemoteParams {
            name: "origin".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect("upsert local remote");

    // Populate quota-cache.json BEFORE startup push so we can prove catch-up upload invalidates it!
    let pre_quota = get_remote_quota_with_options(&paths, Some("origin".to_string()), false)
        .await
        .expect("warm quota cache");
    assert_eq!(pre_quota.from_cache, Some(false));
    let cached_quota = get_remote_quota_with_options(&paths, Some("origin".to_string()), false)
        .await
        .expect("verify quota cache hit");
    assert_eq!(cached_quota.from_cache, Some(true));

    // Ingest 2 distinct sessions into SQLite -> creates pending outbox_events (NOT yet pushed!)
    let (db, cas, clock) = engine.open_store().expect("open_store");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();
    let proj = ProjectIdentity {
        project_id: ProjectId::new("git-feedface12345678").unwrap(),
        name: "startup-seed-proj".to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("feedface12345678feedface12345678feedface".to_string()),
        git_remote_url: Some("github.com/langchou/startup-seed-proj".to_string()),
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: None,
    };

    for idx in 1..=2usize {
        ingest_exported_session(
            &IngestRequest {
                device_id: "dev-startup-seed".to_string(),
                harness: HarnessId::ClaudeCode,
                conversation_id: Some(format!("conv-seed-{idx}")),
                title: format!("Pending Startup Session #{idx}"),
                project_identity_override: Some(proj.clone()),
                created_at: format!("2026-12-04T06:0{idx}:00Z"),
                updated_at: format!("2026-12-04T06:0{idx}:10Z"),
                turns: vec![IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: format!("Pending outbox turn for session #{idx}"),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: format!("2026-12-04T06:0{idx}:05Z"),
                    metadata: None,
                }],
                artifacts: Vec::new(),
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .expect("ingest pending session");
    }

    let (expected_events, expected_sessions) =
        db.count_pending_outbox("origin").expect("count_pending_outbox");
    assert!(expected_events >= 4, "expected >= 4 pending outbox events");
    assert_eq!(expected_sessions, 2, "expected 2 distinct pending sessions");

    // 1. Start SyncService with auto_push=false first -> MUST immediately seed pending counts
    //    on startup (NEVER falsely reporting 0!) and expose `pendingUploadSessions` in DaemonState JSON.
    let svc_seed_only = Arc::new(SyncService::new(paths.clone(), Arc::clone(&engine)));
    let started_no_push = svc_seed_only
        .start(Some(3600.0), Some(300.0), Some("origin".to_string()), Some(false))
        .await
        .expect("start sync service (auto_push=false)");
    let state_json = started_no_push.state.expect("daemon state JSON");
    assert_eq!(state_json["pendingUpload"], Value::Bool(true));
    assert_eq!(
        state_json["pendingUploadCommits"].as_u64(),
        Some(expected_events),
        "SyncService::start() MUST immediately seed pendingUploadCommits from SQLite"
    );
    assert_eq!(
        state_json["pendingUploadSessions"].as_u64(),
        Some(2),
        "DaemonState JSON MUST expose exact pendingUploadSessions on startup"
    );
    assert_eq!(state_json["trackedSessionsCount"].as_u64(), Some(2));
    assert!(state_json["lastUploadAt"].is_null());
    svc_seed_only.stop(false).await.expect("stop seed-only service");

    // 2. Start SyncService with auto_push=true, 3600s poll interval, and a fast startup catch-up
    //    delay -> startup catch-up timer MUST drain backlog without waiting 3600s, advance
    //    `lastUploadAt`, clear pending counts to 0, and invalidate `quota-cache.json`!
    let svc_catchup = Arc::new(
        SyncService::new(paths.clone(), Arc::clone(&engine))
            .with_startup_catchup_delay(Duration::from_millis(80)),
    );
    let started_catchup = svc_catchup
        .start(Some(3600.0), Some(300.0), Some("origin".to_string()), Some(true))
        .await
        .expect("start sync service with catch-up");
    let init_state = started_catchup.state.expect("initial catchup state");
    assert_eq!(init_state["pendingUpload"], Value::Bool(true));
    assert_eq!(init_state["pendingUploadCommits"].as_u64(), Some(expected_events));
    assert_eq!(init_state["pendingUploadSessions"].as_u64(), Some(2));

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut final_state = init_state;
    while Instant::now() < deadline {
        if let Some(st) = svc_catchup.status().await.state {
            if st["pendingUploadCommits"].as_u64() == Some(0) && st["lastUploadAt"].is_string() {
                final_state = st;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    assert_eq!(
        final_state["pendingUpload"],
        Value::Bool(false),
        "startup catch-up push must drain backlog without waiting for 3600s poll interval"
    );
    assert_eq!(final_state["pendingUploadCommits"].as_u64(), Some(0));
    assert_eq!(final_state["pendingUploadSessions"].as_u64(), Some(0));
    assert!(
        final_state["lastUploadAt"].is_string(),
        "DaemonState.lastUploadAt MUST advance after startup catch-up upload"
    );
    assert_eq!(db.count_pending_outbox("origin").unwrap(), (0, 0));

    // Quota cache MUST have been invalidated automatically by the catch-up push!
    let post_quota = get_remote_quota_with_options(&paths, Some("origin".to_string()), false)
        .await
        .expect("probe quota after catch-up push");
    assert_eq!(
        post_quota.from_cache,
        Some(false),
        "quota-cache.json MUST invalidate immediately after upload"
    );
    assert!(
        post_quota.packfile_count.unwrap_or(0) >= 1,
        "remote quota should immediately reflect newly uploaded HPAK1 packfile"
    );

    svc_catchup.stop(false).await.expect("stop catch-up service");
}

// ---------------------------------------------------------------------------
// 37. Desktop Engine Turbo — Heatmap Generation Cache & Covering Index,
//     Bulk Session Queries + Live Binding States, and Fast SQL Status Counts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_activity_heatmap_write_generation_cache_content_bytes_and_30d_window() {
    use chrono::{Duration as ChronoDuration, Local, TimeZone};
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, ProjectId};
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType};
    use huma_core::traits::DlpPolicy;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-heatmap-cache"), Some("Heatmap Cache Mac"))
        .await
        .expect("init_huma");

    let (db, cas, clock) = engine.open_store().expect("open_store");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();
    let proj = ProjectIdentity {
        project_id: ProjectId::new("git-aabbccdd11223344").unwrap(),
        name: "heatmap-cache-repo".to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("aabbccdd11223344aabbccdd11223344aabbccdd".to_string()),
        git_remote_url: Some("github.com/langchou/heatmap-cache".to_string()),
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: None,
    };

    let today_local = Local::now().date_naive();
    let local_noon_iso = |days_ago: i64| -> String {
        let d = today_local - ChronoDuration::days(days_ago);
        let naive_dt = d.and_hms_opt(12, 0, 0).unwrap();
        Local
            .from_local_datetime(&naive_dt)
            .earliest()
            .expect("local noon")
            .to_utc()
            .to_rfc3339()
    };

    let ts_today = local_noon_iso(0);
    let ts_10d_ago = local_noon_iso(10);
    let ts_45d_ago = local_noon_iso(45);
    let ts_60d_ago = local_noon_iso(60);

    let today_msg_1 = "hello heatmap 🚀";
    let today_msg_2 = "fresh turn after cache invalidation";

    ingest_exported_session(
        &IngestRequest {
            device_id: "dev-heatmap-cache".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-cache-claude".to_string()),
            title: "Cache Claude Session".to_string(),
            project_identity_override: Some(proj.clone()),
            created_at: ts_45d_ago.clone(),
            updated_at: ts_today.clone(),
            turns: vec![
                IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "older-turn-45d".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: ts_45d_ago.clone(),
                    metadata: None,
                },
                IngestTurn {
                    step_index: Some(1),
                    role: TurnRole::Assistant,
                    turn_type: TurnType::Message,
                    content: today_msg_1.to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: ts_today.clone(),
                    metadata: None,
                },
            ],
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        &dlp,
        &policy,
    )
    .expect("ingest initial session");

    let gen_after_first = db.write_generation();
    let first = engine
        .get_activity_heatmap(None, Some(30))
        .expect("cold heatmap");
    assert_eq!(first.total_sessions, 1);
    assert_eq!(first.total_turns, 2);
    assert_eq!(first.today_turns, 1);
    assert_eq!(first.last_30d_sessions, 1);
    assert_eq!(
        first.days.last().unwrap().bytes,
        today_msg_1.len() as u64,
        "today bytes must match exact UTF-8 turns.content_bytes"
    );

    // Mutate content_bytes via raw SQL WITHOUT bumping write_generation() -> cache MUST still hit!
    db.with_raw_connection(|conn| {
        conn.execute("UPDATE turns SET content_bytes = 999999", [])?;
        Ok(())
    })
    .expect("raw sql tamper");
    assert_eq!(db.write_generation(), gen_after_first);

    let cached = engine
        .get_activity_heatmap(None, Some(30))
        .expect("cached heatmap");
    assert_eq!(
        cached, first,
        "unchanged write_generation MUST return cached heatmap without re-querying SQLite"
    );
    assert_eq!(cached.days.last().unwrap().bytes, today_msg_1.len() as u64);

    // Restore accurate content_bytes before committing new writes via normal ingest
    db.with_raw_connection(|conn| {
        conn.execute(
            "UPDATE turns SET content_bytes = LENGTH(CAST(content_text AS BLOB))",
            [],
        )?;
        Ok(())
    })
    .expect("restore content_bytes");

    // Ingest new turn on Session 1 (today), Session 2 (codex 10d ago), and Session 3 (codex 60d ago)
    ingest_exported_session(
        &IngestRequest {
            device_id: "dev-heatmap-cache".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-cache-claude".to_string()),
            title: "Cache Claude Session".to_string(),
            project_identity_override: Some(proj.clone()),
            created_at: ts_45d_ago.clone(),
            updated_at: ts_today.clone(),
            turns: vec![
                IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "older-turn-45d".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: ts_45d_ago.clone(),
                    metadata: None,
                },
                IngestTurn {
                    step_index: Some(1),
                    role: TurnRole::Assistant,
                    turn_type: TurnType::Message,
                    content: today_msg_1.to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: ts_today.clone(),
                    metadata: None,
                },
                IngestTurn {
                    step_index: Some(2),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: today_msg_2.to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: ts_today.clone(),
                    metadata: None,
                },
            ],
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        &dlp,
        &policy,
    )
    .expect("ingest updated claude session");

    for (cid, ts, body) in [
        ("conv-cache-codex-recent", &ts_10d_ago, "codex recent 10d"),
        ("conv-cache-codex-old", &ts_60d_ago, "codex old 60d"),
    ] {
        ingest_exported_session(
            &IngestRequest {
                device_id: "dev-heatmap-cache".to_string(),
                harness: HarnessId::Codex,
                conversation_id: Some(cid.to_string()),
                title: cid.to_string(),
                project_identity_override: Some(proj.clone()),
                created_at: ts.clone(),
                updated_at: ts.clone(),
                turns: vec![IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: body.to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: ts.clone(),
                    metadata: None,
                }],
                artifacts: Vec::new(),
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .expect("ingest codex session");
    }

    assert!(
        db.write_generation() > gen_after_first,
        "ingesting new turns MUST advance write_generation"
    );

    let refreshed = engine
        .get_activity_heatmap(None, Some(30))
        .expect("refreshed heatmap");
    assert_eq!(refreshed.total_sessions, 3);
    assert_eq!(refreshed.total_turns, 5);
    assert_eq!(refreshed.today_turns, 2);
    assert_eq!(
        refreshed.last_30d_sessions, 2,
        "60d-ago codex session MUST be excluded from last_30d_sessions"
    );
    assert_eq!(
        refreshed.days.last().unwrap().bytes,
        (today_msg_1.len() + today_msg_2.len()) as u64,
        "refreshed today bytes MUST equal exact sum of today's content_bytes"
    );

    let codex_rep = engine
        .get_activity_heatmap(Some("codex"), Some(30))
        .expect("codex heatmap");
    assert_eq!(codex_rep.total_sessions, 2);
    assert_eq!(codex_rep.total_turns, 2);
    assert_eq!(codex_rep.last_30d_sessions, 1);

    // Verify SQLite uses the covering index idx_turns_created_session_bytes on Query 1 & Query 3
    // (both unfiltered and harness-filtered!) with range seek (created_at>?) on Query 3.
    let plan_lines: Vec<String> = db
        .with_read_connection(|conn| {
            let mut out = Vec::new();
            for sql in [
                "EXPLAIN QUERY PLAN
                 SELECT COALESCE(date(t.created_at, 'localtime'), substr(t.created_at, 1, 10)) AS day_key,
                        COUNT(DISTINCT t.session_id), COUNT(*), COALESCE(SUM(t.content_bytes), 0)
                 FROM turns t CROSS JOIN sessions s
                 WHERE s.session_id = t.session_id
                 GROUP BY day_key",
                "EXPLAIN QUERY PLAN
                 SELECT COALESCE(date(t.created_at, 'localtime'), substr(t.created_at, 1, 10)) AS day_key,
                        COUNT(DISTINCT t.session_id), COUNT(*), COALESCE(SUM(t.content_bytes), 0)
                 FROM turns t CROSS JOIN sessions s
                 WHERE s.origin_harness = 'codex' AND s.session_id = t.session_id
                 GROUP BY day_key",
                "EXPLAIN QUERY PLAN
                 SELECT COUNT(DISTINCT COALESCE(t.session_id, ''))
                 FROM turns t CROSS JOIN sessions s
                 WHERE s.session_id = t.session_id
                   AND t.created_at >= '2026-11-01'
                   AND COALESCE(date(t.created_at, 'localtime'), substr(t.created_at, 1, 10)) >= '2026-11-02'
                   AND COALESCE(date(t.created_at, 'localtime'), substr(t.created_at, 1, 10)) <= '2026-12-05'",
                "EXPLAIN QUERY PLAN
                 SELECT COUNT(DISTINCT COALESCE(t.session_id, ''))
                 FROM turns t CROSS JOIN sessions s
                 WHERE s.origin_harness = 'codex' AND s.session_id = t.session_id
                   AND t.created_at >= '2026-11-01'
                   AND COALESCE(date(t.created_at, 'localtime'), substr(t.created_at, 1, 10)) >= '2026-11-02'
                   AND COALESCE(date(t.created_at, 'localtime'), substr(t.created_at, 1, 10)) <= '2026-12-05'",
            ] {
                let mut stmt = conn.prepare(sql)?;
                let mut rows = stmt.query([])?;
                let mut joined = Vec::new();
                while let Some(r) = rows.next()? {
                    joined.push(r.get::<_, String>(3)?);
                }
                out.push(joined.join(" | "));
            }
            Ok(out)
        })
        .expect("explain query plan");
    for (idx, plan) in plan_lines.iter().enumerate() {
        assert!(
            plan.contains("COVERING INDEX idx_turns_created_session_bytes"),
            "Heatmap query #{idx} MUST use covering index idx_turns_created_session_bytes, got: {plan}"
        );
    }
    assert!(
        plan_lines[2].contains("created_at>?"),
        "Unfiltered Query 3 MUST range-seek idx_turns_created_session_bytes on created_at, got: {}",
        plan_lines[2]
    );
    assert!(
        plan_lines[3].contains("created_at>?"),
        "Filtered Query 3 MUST range-seek idx_turns_created_session_bytes on created_at, got: {}",
        plan_lines[3]
    );
}

#[tokio::test]
async fn list_sessions_bulk_queries_counts_heads_tags_dlp_and_live_binding_sync_states() {
    use huma_adapters::generic::jsonl_driver::write_jsonl_records;
    use huma_adapters::tier1::claude_code::encode_claude_project_path;
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, OrgId, ProjectId, SessionId};
    use huma_core::ingest::{
        create_explicit_fork, ingest_exported_session, ExplicitForkRequest, IngestRequest,
        IngestTurn,
    };
    use huma_core::model::{
        DlpActionTaken, DlpAuditEvent, DlpTargetKind, ForkReason, Project, ProjectKind,
        SnapshotKind, TurnRole, TurnStatus, TurnType,
    };
    use huma_core::traits::DlpPolicy;
    use std::str::FromStr;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let alpha_dir = home.join("workspace").join("alpha-bulk");
    fs::create_dir_all(&alpha_dir).unwrap();

    let env = AdapterEnv::with_home(&home).with_macos(true);
    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), env.clone());
    engine
        .init_huma(None, Some("dev-bulk"), Some("Bulk Test Mac"))
        .await
        .expect("init_huma");

    let encoded_alpha = encode_claude_project_path(&env, &alpha_dir);
    let claude_proj_dir = home.join(".claude").join("projects").join(&encoded_alpha);

    let write_live_claude = |conv_id: &str, title: &str, text: &str| {
        let jsonl = claude_proj_dir.join(format!("{conv_id}.jsonl"));
        write_jsonl_records(
            &jsonl,
            &[
                json!({
                    "type": "summary",
                    "summary": title,
                    "sessionId": conv_id,
                    "cwd": alpha_dir.to_string_lossy(),
                }),
                json!({
                    "type": "user",
                    "uuid": format!("{conv_id}-u1"),
                    "parentUuid": null,
                    "sessionId": conv_id,
                    "cwd": alpha_dir.to_string_lossy(),
                    "timestamp": "2026-12-04T08:00:00.000Z",
                    "message": { "role": "user", "content": text },
                }),
                json!({
                    "type": "assistant",
                    "uuid": format!("{conv_id}-a1"),
                    "parentUuid": format!("{conv_id}-u1"),
                    "sessionId": conv_id,
                    "cwd": alpha_dir.to_string_lossy(),
                    "timestamp": "2026-12-04T08:00:05.000Z",
                    "message": {
                        "role": "assistant",
                        "content": [{ "type": "text", "text": "Acknowledged." }],
                    },
                }),
            ],
        )
        .expect("write claude jsonl");
    };

    let conv_synced = "aaaaaaaa-1111-4111-8111-111111111111";
    let conv_modified = "bbbbbbbb-2222-4222-8222-222222222222";
    let conv_untracked = "cccccccc-3333-4333-8333-333333333333";

    // Seed two live sessions first and ingest them so they receive bindings
    write_live_claude(conv_synced, "Synced Alpha Session", "Initial synced prompt");
    write_live_claude(conv_modified, "Modified Alpha Session", "Initial modified prompt");

    let initial_ingest = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .expect("initial ingest");
    assert_eq!(initial_ingest.created, 2);

    // Seed a third live session AFTER ingest so it remains untracked
    write_live_claude(
        conv_untracked,
        "Untracked Alpha Session",
        "Never ingested live prompt",
    );

    let (db, cas, clock) = engine.open_store().expect("open_store");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    // Mark conv_modified's binding with a stale mtime so live scan classifies it as "modified"
    let mut mod_binding = db
        .find_binding(HarnessId::ClaudeCode, conv_modified)
        .expect("find modified binding")
        .expect("modified binding exists");
    mod_binding.last_ingested_mtime_ms = Some(1);
    db.upsert_binding(&mod_binding)
        .expect("backdate modified binding mtime");

    // Enrich conv_synced session with forked + synthesized heads, OR-Set tags (2 active, 1 removed),
    // and explicit DLP audit events (match_count 3 + match_count 0 -> max(0,1)=1 => +4)
    let synced_binding = db
        .find_binding(HarnessId::ClaudeCode, conv_synced)
        .expect("find synced binding")
        .expect("synced binding exists");
    let synced_sid = synced_binding.session_id;
    let base_head_id = synced_binding.head_id.clone();

    let fork_outcome = create_explicit_fork(
        &ExplicitForkRequest {
            session_id: synced_sid,
            source_head_id: base_head_id.clone(),
            target_device_id: "dev-bulk".to_string(),
            target_owner_actor_id: None,
            target_harness: HarnessId::ClaudeCode,
            branch_name: Some("alt-branch".to_string()),
            fork_reason: ForkReason::ManualFork,
            target_conversation_id: None,
            bind_locally: false,
            created_at: None,
        },
        &db,
        cas.as_ref(),
        &clock,
    )
    .expect("create explicit fork");

    let synth_res = engine
        .synthesize_heads(
            &synced_sid.to_string(),
            vec![
                base_head_id.as_str().to_string(),
                fork_outcome.head.head_id.as_str().to_string(),
            ],
            Some("Merged Plan".to_string()),
            Some("Combined both heads cleanly.".to_string()),
            None,
        )
        .expect("synthesize heads");
    assert!(!synth_res.new_head_id.is_empty());

    db.add_session_tag(synced_sid, "billing", clock.tick())
        .expect("add billing tag");
    db.add_session_tag(synced_sid, "alpha", clock.tick())
        .expect("add alpha tag");
    db.add_session_tag(synced_sid, "obsolete", clock.tick())
        .expect("add obsolete tag");
    db.remove_session_tag(synced_sid, "obsolete", clock.tick())
        .expect("remove obsolete tag");

    db.insert_dlp_audit_event(&DlpAuditEvent {
        id: None,
        session_id: synced_sid,
        head_id: base_head_id.clone(),
        target_kind: DlpTargetKind::Turn,
        target_ref: "turn-ref-1".to_string(),
        rule_id: "test-secret".to_string(),
        action_taken: DlpActionTaken::Redacted,
        match_count: 3,
        created_at: "2026-12-04T08:01:00Z".to_string(),
    })
    .expect("insert dlp event 1");
    db.insert_dlp_audit_event(&DlpAuditEvent {
        id: None,
        session_id: synced_sid,
        head_id: base_head_id.clone(),
        target_kind: DlpTargetKind::UserArtifact,
        target_ref: "artifact.txt".to_string(),
        rule_id: "test-secret-zero".to_string(),
        action_taken: DlpActionTaken::Stripped,
        match_count: 0, // max(0, 1) => 1
        created_at: "2026-12-04T08:01:05Z".to_string(),
    })
    .expect("insert dlp event 2");

    // Add a second project (1 session) and a third empty project (0 sessions)
    let beta_proj = ProjectIdentity {
        project_id: ProjectId::new("git-5566778899aabbcc").unwrap(),
        name: "beta-bulk".to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("5566778899aabbcc5566778899aabbcc55667788".to_string()),
        git_remote_url: Some("github.com/langchou/beta-bulk".to_string()),
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: None,
    };
    let beta_ingest = ingest_exported_session(
        &IngestRequest {
            device_id: "dev-bulk".to_string(),
            harness: HarnessId::Codex,
            conversation_id: Some("conv-beta-codex".to_string()),
            title: "Beta Codex Session".to_string(),
            project_identity_override: Some(beta_proj.clone()),
            created_at: "2026-12-04T09:00:00Z".to_string(),
            updated_at: "2026-12-04T09:01:00Z".to_string(),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "Beta clean prompt".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-04T09:00:00Z".to_string(),
                metadata: None,
            }],
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        &dlp,
        &policy,
    )
    .expect("ingest beta session");

    let empty_pid = ProjectId::new("git-0000000011111111").unwrap();
    let empty_proj_hlc = clock.tick();
    db.upsert_project(&Project {
        project_id: empty_pid.clone(),
        org_id: OrgId::local(),
        name: "empty-project".to_string(),
        name_hlc: empty_proj_hlc,
        kind: ProjectKind::Git,
        git_root_commit: None,
        git_remote_url: None,
        harnesses: Vec::new(),
        created_at: "2026-12-04T07:00:00Z".to_string(),
        updated_hlc: empty_proj_hlc,
    })
    .expect("insert empty project");

    // 1. Verify list_projects_sync & list_sessions(include_live = true) bulk queries
    let sync_projects = engine.list_projects_sync().expect("list_projects_sync");
    let listed = engine
        .list_sessions(None, None, true, false)
        .await
        .expect("list_sessions include_live");

    assert_eq!(sync_projects.len(), 3);
    assert_eq!(listed.projects.len(), 3);
    let counts_map: HashMap<String, usize> = listed
        .projects
        .iter()
        .map(|p| {
            (
                p.meta["fingerprint"].as_str().unwrap().to_string(),
                p.session_count,
            )
        })
        .collect();
    let sync_counts_map: HashMap<String, usize> = sync_projects
        .iter()
        .map(|p| {
            (
                p.meta["fingerprint"].as_str().unwrap().to_string(),
                p.session_count,
            )
        })
        .collect();
    assert_eq!(counts_map, sync_counts_map);
    assert_eq!(counts_map.get(empty_pid.as_str()).copied(), Some(0));
    assert_eq!(
        counts_map.get(beta_proj.project_id.as_str()).copied(),
        Some(1)
    );
    assert_eq!(
        counts_map
            .get(synced_binding.bound_project_id.as_str())
            .copied(),
        Some(2)
    );

    // 2. Verify heads, tags, DLP redaction sums on sessions
    let synced_item = listed
        .sessions
        .iter()
        .find(|s| s["sessionId"].as_str() == Some(&synced_sid.to_string()))
        .expect("synced session in list");
    assert_eq!(synced_item["headCount"], 3);
    assert_eq!(synced_item["heads"].as_array().unwrap().len(), 3);
    assert_eq!(synced_item["mergeCount"], 1);
    assert_eq!(
        synced_item["meta"]["tags"],
        json!(["alpha", "billing", "claude-code"])
    );
    assert_eq!(synced_item["dlpRedactionsCount"], 4);

    let beta_item = listed
        .sessions
        .iter()
        .find(|s| s["sessionId"].as_str() == Some(&beta_ingest.session_id.to_string()))
        .expect("beta session in list");
    assert_eq!(beta_item["headCount"], 1);
    assert_eq!(beta_item["meta"]["tags"], json!([]));
    assert_eq!(beta_item["dlpRedactionsCount"], 0);

    // 3. Verify get_session_detail uses list_synthesize_turns_for_session accurately
    let synced_slug = synced_item["meta"]["slug"].as_str().unwrap();
    let detail = engine
        .get_session_detail(
            synced_binding.bound_project_id.as_str(),
            synced_slug,
            Some(&synced_sid.to_string()),
            Some(&synth_res.new_head_id),
            None,
        )
        .expect("get_session_detail");
    assert_eq!(
        detail.merges.len(),
        1,
        "get_session_detail MUST return synthesize turn via list_synthesize_turns_for_session"
    );
    assert_eq!(detail.merges[0]["strategy"], "synthesize");

    // 4. Verify live_sessions sync states (synced / modified / untracked) & trackedSlug
    assert_eq!(listed.live_sessions.len(), 3);
    assert_eq!(listed.untracked_live_sessions.len(), 1);
    assert_eq!(
        listed.untracked_live_sessions[0]["summary"]["conversationId"],
        conv_untracked
    );

    let find_live = |cid: &str| {
        listed
            .live_sessions
            .iter()
            .find(|e| e["summary"]["conversationId"].as_str() == Some(cid))
            .unwrap_or_else(|| panic!("missing live entry {cid}"))
    };
    let live_synced = find_live(conv_synced);
    assert_eq!(live_synced["syncState"], "synced");
    assert_eq!(live_synced["trackedSlug"], synced_slug);
    assert!(live_synced["trackedTurnCount"].as_u64().unwrap_or(0) >= 2);

    let live_modified = find_live(conv_modified);
    assert_eq!(live_modified["syncState"], "modified");
    let mod_sess = db
        .get_session(SessionId::from_str(&mod_binding.session_id.to_string()).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(live_modified["trackedSlug"], mod_sess.display_slug);

    let live_untracked = find_live(conv_untracked);
    assert_eq!(live_untracked["syncState"], "untracked");
    assert!(live_untracked["trackedSlug"].is_null());

    // 5. Verify ingest_sessions fast-skips synced session using bulk bindings map + cached identity
    let second_ingest = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            force: false,
            ..Default::default()
        })
        .await
        .expect("second ingest with bulk bindings");
    assert_eq!(second_ingest.created, 1, "only conv_untracked created");
    assert!(
        second_ingest.unchanged >= 1,
        "conv_synced MUST fast-skip as unchanged"
    );
}

#[tokio::test]
async fn get_status_fast_sql_counts_projects_and_pending_outbox() {
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, OrgId, ProjectId};
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{Project, ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType};
    use huma_core::traits::DlpPolicy;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let remote_dir = tmp.path().join("remote-status");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(Some("main"), Some("dev-status-fast"), Some("Status Mac"))
        .await
        .expect("init_huma");

    // 1. Fresh empty store with defaultRemote = null
    let empty_status = engine.get_status(false).await.expect("empty get_status");
    assert_eq!(empty_status.total_projects, 0);
    assert_eq!(empty_status.total_sessions, 0);
    assert_eq!(empty_status.pending_files_count, 0);
    assert!(empty_status.is_clean);
    assert!(empty_status.head_commit.is_none());

    // 2. Seed 3 projects (2 with sessions + 1 empty)
    let (db, cas, clock) = engine.open_store().expect("open_store");
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    for (idx, fp) in [
        (1usize, "git-1111222233334444"),
        (2usize, "git-5555666677778888"),
    ] {
        let proj = ProjectIdentity {
            project_id: ProjectId::new(fp).unwrap(),
            name: format!("status-proj-{idx}"),
            kind: ProjectKind::Git,
            root_path: None,
            git_root_commit: Some(format!("{idx:040}")),
            git_remote_url: Some(format!("github.com/langchou/status-proj-{idx}")),
            raw_git_remote_url: None,
            code_commit_sha: None,
            code_branch: None,
        };
        ingest_exported_session(
            &IngestRequest {
                device_id: "dev-status-fast".to_string(),
                harness: HarnessId::ClaudeCode,
                conversation_id: Some(format!("conv-status-{idx}")),
                title: format!("Status Session {idx}"),
                project_identity_override: Some(proj),
                created_at: format!("2026-12-04T10:0{idx}:00Z"),
                updated_at: format!("2026-12-04T10:0{idx}:10Z"),
                turns: vec![IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: format!("Status turn {idx}"),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: format!("2026-12-04T10:0{idx}:05Z"),
                    metadata: None,
                }],
                artifacts: Vec::new(),
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .expect("ingest status session");
    }

    let empty_status_hlc = clock.tick();
    db.upsert_project(&Project {
        project_id: ProjectId::new("git-99990000aaaabbbb").unwrap(),
        org_id: OrgId::local(),
        name: "status-empty-proj".to_string(),
        name_hlc: empty_status_hlc,
        kind: ProjectKind::Git,
        git_root_commit: None,
        git_remote_url: None,
        harnesses: Vec::new(),
        created_at: "2026-12-04T10:00:00Z".to_string(),
        updated_hlc: empty_status_hlc,
    })
    .expect("upsert empty project");

    // Without defaultRemote -> pending_files_count equals total rows in outbox_events
    let expected_all_outbox: u64 = db
        .with_read_connection(|conn| {
            let cnt: i64 = conn.query_row("SELECT COUNT(*) FROM outbox_events", [], |r| r.get(0))?;
            Ok(cnt.max(0) as u64)
        })
        .expect("count outbox_events");
    assert!(expected_all_outbox > 0);

    let status_no_remote = engine
        .get_status(false)
        .await
        .expect("get_status without default remote");
    assert_eq!(status_no_remote.total_projects, 3);
    assert_eq!(status_no_remote.total_sessions, 2);
    assert_eq!(status_no_remote.pending_files_count, expected_all_outbox);
    assert!(!status_no_remote.is_clean);
    assert!(status_no_remote.head_commit.is_some());
    assert_eq!(
        status_no_remote.head_short_sha.as_deref().map(str::len),
        Some(7)
    );

    // 3. Configure default remote -> pending_files_count uses count_pending_outbox("origin")
    upsert_remote(
        &paths,
        UpsertRemoteParams {
            name: "origin".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect("upsert origin remote");

    let (expected_remote_pending, expected_remote_sessions) =
        db.count_pending_outbox("origin").expect("count_pending_outbox");
    assert!(expected_remote_pending > 0);
    assert_eq!(expected_remote_sessions, 2);

    let status_with_remote = engine
        .get_status(false)
        .await
        .expect("get_status with default remote");
    assert_eq!(status_with_remote.total_projects, 3);
    assert_eq!(status_with_remote.total_sessions, 2);
    assert_eq!(
        status_with_remote.pending_files_count,
        expected_remote_pending
    );
    assert!(!status_with_remote.is_clean);

    // 4. Push to origin -> pending drops to 0 and is_clean becomes true
    push_remote(&paths, &engine, Some("origin"))
        .await
        .expect("push_remote");

    let status_clean = engine
        .get_status(false)
        .await
        .expect("get_status after push");
    assert_eq!(status_clean.total_projects, 3);
    assert_eq!(status_clean.total_sessions, 2);
    assert_eq!(status_clean.pending_files_count, 0);
    assert!(status_clean.is_clean);
}

// ---------------------------------------------------------------------------
// 38. Sync Resilience — Panic-Proof run_loop, RAII Phase Reset, Per-Session
//     Ingest Isolation, Remote Sync Continuation, & Cold-Pull Catch-Up
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sync_service_cycle_panic_keeps_run_loop_alive_resets_phase_and_records_last_error() {
    use crate::remotes::is_remote_sync_in_flight;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let remote_dir = tmp.path().join("remote-panic-test");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(
        paths.clone(),
        AdapterEnv::with_home(&home),
    ));
    engine
        .init_huma(None, Some("dev-panic-resilience"), Some("Panic Test Mac"))
        .await
        .expect("init_huma");

    upsert_remote(
        &paths,
        UpsertRemoteParams {
            name: "origin".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect("upsert local remote");

    let svc = Arc::new(SyncService::new(paths.clone(), Arc::clone(&engine)));
    let state_events = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let events_cb = Arc::clone(&state_events);
    svc.set_state_change_callback(Arc::new(move |rep| {
        if let Some(st) = rep.state {
            events_cb.lock().unwrap().push(st);
        }
    }));

    svc.start(Some(3600.0), Some(300.0), Some("origin".to_string()), Some(false))
        .await
        .expect("start SyncService");

    // 1. Inject a one-shot panic inside execute_sync_cycle after phase transitions to "snapshotting"
    let panic_calls = Arc::new(AtomicUsize::new(0));
    let panic_calls_cb = Arc::clone(&panic_calls);
    svc.set_cycle_fault_hook(Some(Arc::new(move || {
        if panic_calls_cb.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
            panic!("simulated disagg panic inside cycle");
        }
    })));

    let first_res = svc.sync_now(Some("origin".to_string()), Some(true)).await;
    let first_err = first_res.expect_err("panicking sync cycle must surface Err");
    assert!(
        first_err.message.contains("simulated disagg panic inside cycle"),
        "error message should preserve panic reason: {}",
        first_err.message
    );

    let after_panic = svc.status().await.state.expect("status after panic");
    assert_ne!(after_panic["phase"], "snapshotting");
    assert_ne!(after_panic["phase"], "uploading");
    assert_eq!(after_panic["phase"], "error");
    assert!(
        after_panic["lastError"]
            .as_str()
            .is_some_and(|e| e.contains("simulated disagg panic inside cycle")),
        "lastError must record panic details, got: {:?}",
        after_panic["lastError"]
    );
    assert!(after_panic["activeRemote"].is_null());
    assert!(after_panic["uploadProgress"].is_null());
    assert!(
        !is_remote_sync_in_flight(&paths, "origin"),
        "single-flight remote guard MUST release on unwind"
    );

    let logs = svc.read_logs_sync(100);
    assert!(
        logs.lines.iter().any(|l| {
            l.contains("[sync] cycle panicked")
                && l.contains("simulated disagg panic inside cycle")
        }),
        "sync.log must record [sync] cycle panicked, got: {:?}",
        logs.lines
    );

    // 2. run_loop MUST remain alive and process a subsequent sync_now in "daemon" mode cleanly!
    let second_res = svc
        .sync_now(Some("origin".to_string()), Some(true))
        .await
        .expect("second sync_now after panic must succeed");
    assert_eq!(
        second_res.mode, "daemon",
        "run_loop must still be alive (daemon mode, not direct fallback)"
    );
    assert!(second_res.completed);
    let after_recovery = svc.status().await.state.expect("status after recovery");
    assert_eq!(after_recovery["phase"], "watching");
    assert!(after_recovery["lastError"].is_null());

    // 3. Direct SyncPhaseResetGuard unwind test for manual sync path (git_sync)
    let _gen = svc.begin_manual_remote_sync("origin", "uploading").await;
    assert_eq!(svc.status().await.state.unwrap()["phase"], "uploading");
    let guard = svc.phase_reset_guard(Some("origin".to_string()));
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _held = guard;
        panic!("simulated manual git_sync panic");
    }));
    assert!(caught.is_err());
    let after_guard_drop = svc.status().await.state.expect("status after guard drop");
    assert_ne!(after_guard_drop["phase"], "uploading");
    assert_ne!(after_guard_drop["phase"], "snapshotting");
    assert_eq!(after_guard_drop["phase"], "error");
    assert!(after_guard_drop["activeRemote"].is_null());
    assert!(after_guard_drop["uploadProgress"].is_null());

    // 4. reload_config_from_disk MUST heal stale phase AND respawn a finished run_loop task!
    svc.force_stale_phase_for_test("snapshotting", Some("origin".to_string()))
        .await;
    svc.abort_run_loop_for_test().await;
    svc.reload_config_from_disk().await;

    let after_reload = svc.status().await.state.expect("status after reload");
    assert_eq!(
        after_reload["phase"], "idle",
        "stale snapshotting phase with no sync in flight must reset to idle"
    );
    assert!(after_reload["activeRemote"].is_null());

    let third_res = svc
        .sync_now(Some("origin".to_string()), Some(true))
        .await
        .expect("sync_now after respawn must succeed");
    assert_eq!(
        third_res.mode, "daemon",
        "reload_config_from_disk MUST respawn dead run_loop so daemon mode resumes"
    );

    svc.stop(false).await.expect("stop SyncService");
}

#[tokio::test]
async fn sync_service_proceeds_to_remote_sync_when_ingest_fails_or_panics() {
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, ProjectId};
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType};
    use huma_core::traits::DlpPolicy;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    let tmp = TempDir::new().expect("tempdir");
    let home_a = tmp.path().join("home-a");
    let home_b = tmp.path().join("home-b");
    let remote_dir = tmp.path().join("shared-remote");
    fs::create_dir_all(&home_a).unwrap();
    fs::create_dir_all(&home_b).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();

    let paths_a = HumaPaths::from_home(home_a.join(".huma"));
    let engine_a = Arc::new(V2Engine::with_adapter_env(
        paths_a.clone(),
        AdapterEnv::with_home(&home_a),
    ));
    engine_a
        .init_huma(None, Some("dev-ingest-a"), Some("Device A"))
        .await
        .unwrap();
    upsert_remote(
        &paths_a,
        UpsertRemoteParams {
            name: "origin".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let paths_b = HumaPaths::from_home(home_b.join(".huma"));
    let engine_b = Arc::new(V2Engine::with_adapter_env(
        paths_b.clone(),
        AdapterEnv::with_home(&home_b),
    ));
    engine_b
        .init_huma(None, Some("dev-ingest-b"), Some("Device B"))
        .await
        .unwrap();
    upsert_remote(
        &paths_b,
        UpsertRemoteParams {
            name: "origin".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let proj = ProjectIdentity {
        project_id: ProjectId::new("git-deadbeef12345678").unwrap(),
        name: "ingest-fallback-proj".to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("deadbeef12345678deadbeef12345678deadbeef".to_string()),
        git_remote_url: Some("github.com/huma-test/ingest-fallback".to_string()),
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: None,
    };

    // Device A ingests session A1 and pushes to shared remote
    let (db_a, cas_a, clock_a) = engine_a.open_store().unwrap();
    let sess_a1 = ingest_exported_session(
        &IngestRequest {
            device_id: "dev-ingest-a".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-remote-a1".to_string()),
            title: "Remote Session A1".to_string(),
            project_identity_override: Some(proj.clone()),
            created_at: "2026-12-05T01:00:00Z".to_string(),
            updated_at: "2026-12-05T01:00:10Z".to_string(),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "Remote A1 content".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-05T01:00:05Z".to_string(),
                metadata: None,
            }],
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db_a,
        cas_a.as_ref(),
        &clock_a,
        &DefaultDlpScanner::new(),
        &DlpPolicy::enterprise_default(),
    )
    .unwrap();
    push_remote(&paths_a, &engine_a, Some("origin"))
        .await
        .expect("Device A push A1");

    // Device B already has a queued local session B1 in outbox
    let (db_b, cas_b, clock_b) = engine_b.open_store().unwrap();
    let _sess_b1 = ingest_exported_session(
        &IngestRequest {
            device_id: "dev-ingest-b".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-local-b1".to_string()),
            title: "Local Queued Session B1".to_string(),
            project_identity_override: Some(proj.clone()),
            created_at: "2026-12-05T01:01:00Z".to_string(),
            updated_at: "2026-12-05T01:01:10Z".to_string(),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "Queued local B1 content".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-05T01:01:05Z".to_string(),
                metadata: None,
            }],
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db_b,
        cas_b.as_ref(),
        &clock_b,
        &DefaultDlpScanner::new(),
        &DlpPolicy::enterprise_default(),
    )
    .unwrap();
    assert!(db_b.count_pending_outbox("origin").unwrap().0 > 0);

    // Fault hook on Device B's ingest_sessions: 1st call returns Err, 2nd call panics!
    let fault_step = Arc::new(AtomicUsize::new(0));
    let fault_step_cb = Arc::clone(&fault_step);
    engine_b.set_ingest_batch_fault_hook(Some(Arc::new(move || {
        match fault_step_cb.fetch_add(1, AtomicOrdering::SeqCst) {
            0 => Err("simulated local ingest failure".to_string()),
            _ => panic!("simulated local ingest panic"),
        }
    })));

    let svc_b = Arc::new(SyncService::new(paths_b.clone(), Arc::clone(&engine_b)));
    svc_b
        .start(Some(3600.0), Some(300.0), Some("origin".to_string()), Some(false))
        .await
        .expect("start svc_b");

    // 1st sync_now: ingest returns Err -> MUST STILL pull A1 and push queued B1!
    let res1 = svc_b
        .sync_now(Some("origin".to_string()), Some(true))
        .await
        .expect("remote sync must succeed despite local ingest Err");
    assert!(res1.completed);
    assert!(
        db_b.get_session(sess_a1.session_id).unwrap().is_some(),
        "Device B MUST pull remote session A1 even when local ingest returned Err"
    );
    assert_eq!(
        db_b.count_pending_outbox("origin").unwrap().0,
        0,
        "Device B MUST push already-queued outbox events even when local ingest returned Err"
    );

    // Device A pushes A2; 2nd sync_now: ingest panics -> MUST STILL pull A2!
    let sess_a2 = ingest_exported_session(
        &IngestRequest {
            device_id: "dev-ingest-a".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-remote-a2".to_string()),
            title: "Remote Session A2".to_string(),
            project_identity_override: Some(proj),
            created_at: "2026-12-05T01:02:00Z".to_string(),
            updated_at: "2026-12-05T01:02:10Z".to_string(),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "Remote A2 content".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-05T01:02:05Z".to_string(),
                metadata: None,
            }],
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db_a,
        cas_a.as_ref(),
        &clock_a,
        &DefaultDlpScanner::new(),
        &DlpPolicy::enterprise_default(),
    )
    .unwrap();
    push_remote(&paths_a, &engine_a, Some("origin"))
        .await
        .expect("Device A push A2");

    let res2 = svc_b
        .sync_now(Some("origin".to_string()), Some(true))
        .await
        .expect("remote sync must succeed despite local ingest panic");
    assert!(res2.completed);
    assert!(
        db_b.get_session(sess_a2.session_id).unwrap().is_some(),
        "Device B MUST pull remote session A2 even when local ingest panicked"
    );

    let logs = svc_b.read_logs_sync(100);
    assert!(logs
        .lines
        .iter()
        .any(|l| l.contains("[sync] ingest warning (continuing remote sync)")));
    assert!(logs
        .lines
        .iter()
        .any(|l| l.contains("[sync] ingest panicked (continuing remote sync)")));

    svc_b.stop(false).await.expect("stop svc_b");
}

#[tokio::test]
async fn ingest_sessions_isolates_per_session_panic_and_error_and_ingests_remaining() {
    use huma_adapters::generic::jsonl_driver::write_jsonl_records;
    use huma_adapters::tier1::claude_code::encode_claude_project_path;
    use huma_core::ids::HarnessId;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let proj_dir = home.join("workspace").join("isolation-repo");
    fs::create_dir_all(&proj_dir).unwrap();

    let env = AdapterEnv::with_home(&home).with_macos(true);
    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), env.clone());
    engine
        .init_huma(None, Some("dev-iso"), Some("Isolation Mac"))
        .await
        .expect("init_huma");

    let encoded_proj = encode_claude_project_path(&env, &proj_dir);
    let claude_proj_dir = home.join(".claude").join("projects").join(&encoded_proj);

    let write_live_claude = |conv_id: &str, title: &str, text: &str, ts: &str| {
        let jsonl = claude_proj_dir.join(format!("{conv_id}.jsonl"));
        write_jsonl_records(
            &jsonl,
            &[
                json!({
                    "type": "summary",
                    "summary": title,
                    "sessionId": conv_id,
                    "cwd": proj_dir.to_string_lossy(),
                }),
                json!({
                    "type": "user",
                    "uuid": format!("{conv_id}-u1"),
                    "parentUuid": null,
                    "sessionId": conv_id,
                    "cwd": proj_dir.to_string_lossy(),
                    "timestamp": ts,
                    "message": { "role": "user", "content": text },
                }),
                json!({
                    "type": "assistant",
                    "uuid": format!("{conv_id}-a1"),
                    "parentUuid": format!("{conv_id}-u1"),
                    "sessionId": conv_id,
                    "cwd": proj_dir.to_string_lossy(),
                    "timestamp": ts,
                    "message": {
                        "role": "assistant",
                        "content": [{ "type": "text", "text": "Done." }],
                    },
                }),
            ],
        )
        .expect("write claude jsonl");
    };

    let conv_good_1 = "11111111-aaaa-4aaa-8aaa-111111111111";
    let conv_panic = "22222222-bbbb-4bbb-8bbb-222222222222";
    let conv_err = "33333333-cccc-4ccc-8ccc-333333333333";
    let conv_good_2 = "44444444-dddd-4ddd-8ddd-444444444444";

    write_live_claude(conv_good_1, "Valid Session 1", "Prompt 1", "2026-12-05T04:01:00.000Z");
    write_live_claude(conv_panic, "Panicking Session", "Prompt panic", "2026-12-05T04:02:00.000Z");
    write_live_claude(conv_err, "Erroring Session", "Prompt error", "2026-12-05T04:03:00.000Z");
    write_live_claude(conv_good_2, "Valid Session 2", "Prompt 2", "2026-12-05T04:04:00.000Z");

    engine.set_ingest_session_hook(Some(Arc::new(move |_harness, conv_id| {
        if conv_id == conv_panic {
            panic!("simulated utf8 char boundary panic");
        }
        if conv_id == conv_err {
            return Err("simulated sqlite commit error".to_string());
        }
        Ok(())
    })));

    let summary = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .expect("ingest_sessions MUST isolate bad sessions and return Ok");

    assert_eq!(summary.created, 2, "both valid sessions must be ingested");
    assert_eq!(summary.failed, 2, "both bad sessions must be counted as failed");

    let (db, _, _) = engine.open_store().expect("open_store");
    assert!(
        db.find_binding(HarnessId::ClaudeCode, conv_good_1)
            .unwrap()
            .is_some(),
        "conv_good_1 must be committed in SQLite"
    );
    assert!(
        db.find_binding(HarnessId::ClaudeCode, conv_good_2)
            .unwrap()
            .is_some(),
        "conv_good_2 must be committed in SQLite even after prior panic/error"
    );
    assert!(
        db.find_binding(HarnessId::ClaudeCode, conv_panic)
            .unwrap()
            .is_none(),
        "panicking session must be skipped cleanly"
    );
    assert!(
        db.find_binding(HarnessId::ClaudeCode, conv_err)
            .unwrap()
            .is_none(),
        "erroring session must be skipped cleanly"
    );

    let logs = crate::sync_service::read_sync_logs_sync(&paths, 100);
    assert!(
        logs.lines.iter().any(|l| {
            l.contains("harness=claude-code")
                && l.contains(conv_panic)
                && l.contains("simulated utf8 char boundary panic")
        }),
        "sync.log must log harness, session ID, and panic message: {:?}",
        logs.lines
    );
    assert!(
        logs.lines.iter().any(|l| {
            l.contains("harness=claude-code")
                && l.contains(conv_err)
                && l.contains("simulated sqlite commit error")
        }),
        "sync.log must log harness, session ID, and error message: {:?}",
        logs.lines
    );
}

#[tokio::test]
async fn ingest_sessions_recovers_from_poisoned_write_db_mutex() {
    use huma_adapters::generic::jsonl_driver::write_jsonl_records;
    use huma_adapters::tier1::claude_code::encode_claude_project_path;
    use huma_core::ids::HarnessId;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let proj_dir = home.join("workspace").join("poison-recovery-repo");
    fs::create_dir_all(&proj_dir).unwrap();

    let env = AdapterEnv::with_home(&home).with_macos(true);
    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(paths.clone(), env.clone()));
    engine
        .init_huma(None, Some("dev-poison"), Some("Poison Recovery Mac"))
        .await
        .expect("init_huma");

    let encoded_proj = encode_claude_project_path(&env, &proj_dir);
    let claude_proj_dir = home.join(".claude").join("projects").join(&encoded_proj);

    let write_live_claude = |conv_id: &str, title: &str, ts: &str| {
        let jsonl = claude_proj_dir.join(format!("{conv_id}.jsonl"));
        write_jsonl_records(
            &jsonl,
            &[
                json!({
                    "type": "summary",
                    "summary": title,
                    "sessionId": conv_id,
                    "cwd": proj_dir.to_string_lossy(),
                }),
                json!({
                    "type": "user",
                    "uuid": format!("{conv_id}-u1"),
                    "parentUuid": null,
                    "sessionId": conv_id,
                    "cwd": proj_dir.to_string_lossy(),
                    "timestamp": ts,
                    "message": { "role": "user", "content": title },
                }),
                json!({
                    "type": "assistant",
                    "uuid": format!("{conv_id}-a1"),
                    "parentUuid": format!("{conv_id}-u1"),
                    "sessionId": conv_id,
                    "cwd": proj_dir.to_string_lossy(),
                    "timestamp": ts,
                    "message": {
                        "role": "assistant",
                        "content": [{ "type": "text", "text": "Ack." }],
                    },
                }),
            ],
        )
        .expect("write claude jsonl");
    };

    // Newer timestamp is visited FIRST by `list_live_sessions` (sorted newest-first)
    let conv_poison = "55555555-eeee-4eee-8eee-555555555555";
    let conv_after = "66666666-ffff-4fff-8fff-666666666666";
    write_live_claude(conv_poison, "Poisoning Write Mutex Session", "2026-12-05T04:10:00.000Z");
    write_live_claude(conv_after, "Session After Poison Recovery", "2026-12-05T04:05:00.000Z");

    let engine_hook = Arc::clone(&engine);
    engine.set_ingest_session_hook(Some(Arc::new(move |_harness, conv_id| {
        if conv_id == conv_poison {
            let (db, _, _) = engine_hook.open_store().expect("open_store in hook");
            // Panic while holding V2Database::conn (write mutex), leaving read_conn unpoisoned!
            let _ = db.with_raw_connection(|_| -> huma_core::CoreResult<()> {
                panic!("simulated panic holding write db mutex");
            });
        }
        Ok(())
    })));

    let summary = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .expect("ingest_sessions MUST recover from poisoned write DB mutex");

    assert_eq!(summary.failed, 1, "poisoning session must be skipped");
    assert_eq!(
        summary.created, 1,
        "subsequent session MUST be ingested after write-mutex db_slot recovery"
    );

    let (fresh_db, _, _) = engine.open_store().expect("open fresh store");
    fresh_db
        .with_raw_connection(|_| Ok(()))
        .expect("reopened write connection must be healthy");
    assert_eq!(fresh_db.count_sessions(None).expect("count_sessions"), 1);
    assert!(
        fresh_db
            .find_binding(HarnessId::ClaudeCode, conv_after)
            .unwrap()
            .is_some(),
        "conv_after must be committed in SQLite after write-mutex recovery"
    );
}

#[tokio::test]
async fn sync_service_cold_pull_catchup_on_autosync_enable_and_remote_bind_with_empty_cursors() {
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, ProjectId};
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType};
    use huma_core::traits::DlpPolicy;

    let tmp = TempDir::new().expect("tempdir");
    let remote_dir = tmp.path().join("shared-cold-pull-remote");
    fs::create_dir_all(&remote_dir).unwrap();

    // Seed remote from Device A
    let home_a = tmp.path().join("home-a");
    fs::create_dir_all(&home_a).unwrap();
    let paths_a = HumaPaths::from_home(home_a.join(".huma"));
    let engine_a = Arc::new(V2Engine::with_adapter_env(
        paths_a.clone(),
        AdapterEnv::with_home(&home_a),
    ));
    engine_a
        .init_huma(None, Some("dev-cold-a"), Some("Seed Mac A"))
        .await
        .unwrap();
    upsert_remote(
        &paths_a,
        UpsertRemoteParams {
            name: "origin".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let (db_a, cas_a, clock_a) = engine_a.open_store().unwrap();
    let remote_session = ingest_exported_session(
        &IngestRequest {
            device_id: "dev-cold-a".to_string(),
            harness: HarnessId::ClaudeCode,
            conversation_id: Some("conv-cold-pull-seed".to_string()),
            title: "Other Machine Remote Session".to_string(),
            project_identity_override: Some(ProjectIdentity {
                project_id: ProjectId::new("git-c01d000012345678").unwrap(),
                name: "cold-pull-proj".to_string(),
                kind: ProjectKind::Git,
                root_path: None,
                git_root_commit: Some("c01d000012345678c01d000012345678c01d0000".to_string()),
                git_remote_url: Some("github.com/huma-test/cold-pull-proj".to_string()),
                raw_git_remote_url: None,
                code_commit_sha: None,
                code_branch: None,
            }),
            created_at: "2026-12-05T03:00:00Z".to_string(),
            updated_at: "2026-12-05T03:00:10Z".to_string(),
            turns: vec![IngestTurn {
                step_index: Some(0),
                role: TurnRole::User,
                turn_type: TurnType::Message,
                content: "Cold pull session payload".to_string(),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-05T03:00:05Z".to_string(),
                metadata: None,
            }],
            artifacts: Vec::new(),
            snapshot_kind: SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db_a,
        cas_a.as_ref(),
        &clock_a,
        &DefaultDlpScanner::new(),
        &DlpPolicy::enterprise_default(),
    )
    .unwrap();
    push_remote(&paths_a, &engine_a, Some("origin"))
        .await
        .expect("Device A push seed");

    // Case 1: Device B has 0 local outbox events, empty sync_cursors, starts with autoSync=false,
    // then enables autoSync=true via config update + reload_config_from_disk -> MUST cold-pull
    // immediately without waiting for the 3600s poll interval!
    let home_b = tmp.path().join("home-b");
    fs::create_dir_all(&home_b).unwrap();
    let paths_b = HumaPaths::from_home(home_b.join(".huma"));
    let engine_b = Arc::new(V2Engine::with_adapter_env(
        paths_b.clone(),
        AdapterEnv::with_home(&home_b),
    ));
    engine_b
        .init_huma(None, Some("dev-cold-b"), Some("Fresh Mac B"))
        .await
        .unwrap();
    upsert_remote(
        &paths_b,
        UpsertRemoteParams {
            name: "origin".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    update_config(
        &paths_b,
        &ConfigPatch {
            auto_sync: Some(false),
            interval_seconds: Some(3600),
            ..Default::default()
        },
    )
    .unwrap();

    let (db_b, _, _) = engine_b.open_store().unwrap();
    assert_eq!(db_b.count_pending_outbox("origin").unwrap(), (0, 0));
    assert!(db_b.list_sync_cursors("origin").unwrap().is_empty());

    let svc_b = Arc::new(
        SyncService::new(paths_b.clone(), Arc::clone(&engine_b))
            .with_startup_catchup_delay(Duration::from_millis(80)),
    );
    svc_b
        .start(Some(3600.0), Some(300.0), Some("origin".to_string()), Some(false))
        .await
        .expect("start svc_b with auto_push=false");

    // Verify no pull occurs while autoSync is disabled
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert!(db_b.get_session(remote_session.session_id).unwrap().is_none());

    // Now enable autoSync=true and reload config -> fast cold-pull catch-up MUST run!
    update_config(
        &paths_b,
        &ConfigPatch {
            auto_sync: Some(true),
            interval_seconds: Some(3600),
            ..Default::default()
        },
    )
    .unwrap();
    svc_b.reload_config_from_disk().await;

    let deadline_b = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline_b {
        if db_b.get_session(remote_session.session_id).unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        db_b.get_session(remote_session.session_id).unwrap().is_some(),
        "enabling autoSync with empty sync_cursors and 0 outbox events MUST trigger immediate cold pull"
    );
    assert!(
        !db_b.list_sync_cursors("origin").unwrap().is_empty(),
        "sync_cursors must be populated after cold pull"
    );
    let logs_b = svc_b.read_logs_sync(100);
    assert!(
        logs_b
            .lines
            .iter()
            .any(|l| l.contains("[service] reloaded config") && l.contains("auto_push=true")),
        "sync.log must log auto_push=true on reload: {:?}",
        logs_b.lines
    );
    svc_b.stop(false).await.expect("stop svc_b");

    // Case 2: Device C starts local-only with autoSync=true and 0 local outbox events, then binds
    // a new remote + reload_config_from_disk -> MUST immediately cold-pull!
    let home_c = tmp.path().join("home-c");
    fs::create_dir_all(&home_c).unwrap();
    let paths_c = HumaPaths::from_home(home_c.join(".huma"));
    let engine_c = Arc::new(V2Engine::with_adapter_env(
        paths_c.clone(),
        AdapterEnv::with_home(&home_c),
    ));
    engine_c
        .init_huma(None, Some("dev-cold-c"), Some("Fresh Mac C"))
        .await
        .unwrap();
    update_config(
        &paths_c,
        &ConfigPatch {
            auto_sync: Some(true),
            interval_seconds: Some(3600),
            ..Default::default()
        },
    )
    .unwrap();

    let svc_c = Arc::new(
        SyncService::new(paths_c.clone(), Arc::clone(&engine_c))
            .with_startup_catchup_delay(Duration::from_millis(80)),
    );
    svc_c
        .start(Some(3600.0), Some(300.0), None, Some(true))
        .await
        .expect("start svc_c local-only");

    upsert_remote(
        &paths_c,
        UpsertRemoteParams {
            name: "origin".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    svc_c.reload_config_from_disk().await;

    let (db_c, _, _) = engine_c.open_store().unwrap();
    let deadline_c = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline_c {
        if db_c.get_session(remote_session.session_id).unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        db_c.get_session(remote_session.session_id).unwrap().is_some(),
        "binding a new default remote with empty sync_cursors MUST trigger immediate cold pull"
    );
    let logs_c = svc_c.read_logs_sync(100);
    assert!(
        logs_c
            .lines
            .iter()
            .any(|l| l.contains("[service] started in-process") && l.contains("auto_push=true")),
        "sync.log must log auto_push=true at startup: {:?}",
        logs_c.lines
    );
    svc_c.stop(false).await.expect("stop svc_c");
}

// ---------------------------------------------------------------------------
// 37. v2.1.9 Real-Time Pull Progress, Phase Transitions, SyncPulled Events,
//     Remote Session/Device Counts & Session originDeviceId
// ---------------------------------------------------------------------------

#[test]
fn pull_progress_report_daemon_state_and_tray_label_contracts() {
    use crate::tray::format_daemon_status_label;
    use crate::types::{DaemonStateFile, DaemonStatusReport, PullProgressReport, SyncPulledEvent};
    use huma_storage::PullProgress;

    let report = PullProgressReport::from_storage(
        "gdrive",
        PullProgress {
            stage: "downloading-packs".to_string(),
            completed_waves: 3,
            total_waves: 10,
            completed_objects: 48,
            total_objects: 120,
            downloaded_bytes: 128 * 1024 * 1024,
            total_bytes: 512 * 1024 * 1024,
            pulled_events: 180,
            pulled_sessions: 42,
            pulled_turns: 310,
            remote_devices: 2,
        },
    );
    let report_json = serde_json::to_value(&report).expect("serialize PullProgressReport");
    assert_eq!(report_json["remoteName"], "gdrive");
    assert_eq!(report_json["stage"], "downloading-packs");
    assert_eq!(report_json["completedWaves"], 3);
    assert_eq!(report_json["totalWaves"], 10);
    assert_eq!(report_json["completedObjects"], 48);
    assert_eq!(report_json["totalObjects"], 120);
    assert_eq!(report_json["downloadedBytes"], 128 * 1024 * 1024);
    assert_eq!(report_json["totalBytes"], 512 * 1024 * 1024);
    assert_eq!(report_json["pulledEvents"], 180);
    assert_eq!(report_json["pulledSessions"], 42);
    assert_eq!(report_json["pulledTurns"], 310);
    assert_eq!(report_json["remoteDevices"], 2);
    let roundtrip: PullProgressReport =
        serde_json::from_value(report_json).expect("deserialize PullProgressReport");
    assert_eq!(roundtrip, report);

    let pulled_ev = SyncPulledEvent {
        remote_name: "gdrive".to_string(),
        pulled_sessions: 42,
        pulled_turns: 310,
        completed_waves: 3,
        total_waves: 10,
    };
    let pulled_ev_json = serde_json::to_value(&pulled_ev).expect("serialize SyncPulledEvent");
    assert_eq!(
        pulled_ev_json,
        json!({
            "remoteName": "gdrive",
            "pulledSessions": 42,
            "pulledTurns": 310,
            "completedWaves": 3,
            "totalWaves": 10,
        })
    );

    // Backward-compatible deserialization of legacy DaemonStateFile without new pull fields
    let legacy_json = json!({
        "status": "running",
        "pid": 1234,
        "startedAt": "2026-12-05T00:00:00Z",
        "stoppedAt": null,
        "intervalMs": 300000,
        "remoteName": "gdrive",
        "autoPush": true,
        "totalTicks": 1,
        "totalCommits": 0,
        "totalSyncs": 1,
        "lastTickAt": "2026-12-05T00:01:00Z",
        "lastSync": null,
        "lastError": null,
        "phase": "idle",
        "paused": false,
        "idleSeconds": 180,
        "pendingUpload": false,
        "pendingUploadCommits": 0,
        "pendingUploadSessions": 0,
        "lastActivityAt": null,
        "lastUploadAt": null,
        "trackedSessionsCount": 5,
        "lastSyncNowNonce": null,
        "sseActive": false,
        "uploadProgress": null,
        "activeRemote": null,
    });
    let mut parsed: DaemonStateFile =
        serde_json::from_value(legacy_json).expect("deserialize legacy DaemonStateFile");
    assert!(parsed.pull_progress.is_none());
    assert!(parsed.last_pull_at.is_none());
    assert!(parsed.last_pull_sessions.is_none());
    assert!(parsed.last_pull_turns.is_none());
    assert!(parsed.remote_sessions_count.is_none());
    assert!(parsed.remote_devices_count.is_none());

    let serialized_empty = serde_json::to_value(&parsed).expect("serialize DaemonStateFile");
    let obj = serialized_empty.as_object().unwrap();
    assert!(!obj.contains_key("pullProgress"));
    assert!(!obj.contains_key("lastPullAt"));
    assert!(!obj.contains_key("lastPullSessions"));
    assert!(!obj.contains_key("lastPullTurns"));
    assert!(!obj.contains_key("remoteSessionsCount"));
    assert!(!obj.contains_key("remoteDevicesCount"));

    parsed.phase = "pulling".to_string();
    parsed.pull_progress = Some(report);
    parsed.last_pull_at = Some("2026-12-05T00:02:00Z".to_string());
    parsed.last_pull_sessions = Some(42);
    parsed.last_pull_turns = Some(310);
    parsed.remote_sessions_count = Some(42);
    parsed.remote_devices_count = Some(2);
    let serialized_full = serde_json::to_value(&parsed).expect("serialize full DaemonStateFile");
    assert_eq!(serialized_full["phase"], "pulling");
    assert_eq!(serialized_full["pullProgress"]["pulledSessions"], 42);
    assert_eq!(serialized_full["lastPullAt"], "2026-12-05T00:02:00Z");
    assert_eq!(serialized_full["lastPullSessions"], 42);
    assert_eq!(serialized_full["lastPullTurns"], 310);
    assert_eq!(serialized_full["remoteSessionsCount"], 42);
    assert_eq!(serialized_full["remoteDevicesCount"], 2);

    // Tray menu status label supports `"pulling"` in both zh-CN and en
    let pulling_status = DaemonStatusReport {
        running: true,
        stale_pid_cleaned: false,
        pid: Some(1234),
        state: Some(serialized_full),
        log_path: "/tmp/sync.log".to_string(),
    };
    assert_eq!(
        format_daemon_status_label(&pulling_status, true),
        "后台同步：正在拉取…"
    );
    assert_eq!(
        format_daemon_status_label(&pulling_status, false),
        "Daemon: Pulling…"
    );
}

#[tokio::test]
async fn sync_service_pulling_to_uploading_to_idle_transitions_and_sync_pulled_events() {
    use crate::types::SyncPulledEvent;
    use huma_storage::mode_a::{BidirectionalSyncReport, PullProgress, PullReport, PushProgress};

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let remote_dir = tmp.path().join("remote-origin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(
        paths.clone(),
        AdapterEnv::with_home(&home),
    ));
    engine
        .init_huma(None, Some("dev-pull-trans"), Some("Pull Transition Mac"))
        .await
        .expect("init_huma");
    upsert_remote(
        &paths,
        UpsertRemoteParams {
            name: "origin".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect("upsert remote");

    let svc = Arc::new(SyncService::new(paths.clone(), Arc::clone(&engine)));
    let state_events = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let state_cb_ref = Arc::clone(&state_events);
    svc.set_state_change_callback(Arc::new(move |rep| {
        if let Some(st) = rep.state {
            state_cb_ref.lock().unwrap().push(st);
        }
    }));
    let pulled_events = Arc::new(std::sync::Mutex::new(Vec::<SyncPulledEvent>::new()));
    let pulled_cb_ref = Arc::clone(&pulled_events);
    svc.set_sync_pulled_callback(Arc::new(move |ev| {
        pulled_cb_ref.lock().unwrap().push(ev);
    }));

    // 1. snapshotting -> pulling
    let _snap_gen = svc.begin_manual_remote_sync("origin", "snapshotting").await;
    assert_eq!(svc.status().await.state.unwrap()["phase"], "snapshotting");

    let sync_gen = svc.set_manual_remote_pulling("origin").await;
    let pull_cb = svc.make_pull_progress_callback("origin".to_string(), sync_gen);
    let push_cb = svc.make_upload_progress_callback("origin".to_string(), sync_gen);

    let after_start_pull = svc.status().await.state.unwrap();
    assert_eq!(after_start_pull["phase"], "pulling");
    assert_eq!(after_start_pull["activeRemote"], "origin");
    assert!(after_start_pull["pullProgress"].is_null());
    assert!(after_start_pull["uploadProgress"].is_null());

    // 2. Listing + downloading-packs (0 sessions committed yet -> no sync:pulled emitted)
    pull_cb(PullProgress {
        stage: "listing".to_string(),
        ..PullProgress::default()
    });
    pull_cb(PullProgress {
        stage: "downloading-packs".to_string(),
        completed_waves: 0,
        total_waves: 2,
        completed_objects: 2,
        total_objects: 6,
        downloaded_bytes: 4096,
        total_bytes: 12288,
        pulled_events: 0,
        pulled_sessions: 0,
        pulled_turns: 0,
        remote_devices: 1,
    });
    assert!(
        pulled_events.lock().unwrap().is_empty(),
        "sync:pulled must not fire before pulled_sessions > 0"
    );

    // 3. Wave 1 commits 3 sessions -> sync:pulled fires & sync.log records wave 1/2
    pull_cb(PullProgress {
        stage: "applying".to_string(),
        completed_waves: 1,
        total_waves: 2,
        completed_objects: 3,
        total_objects: 6,
        downloaded_bytes: 6144,
        total_bytes: 12288,
        pulled_events: 15,
        pulled_sessions: 3,
        pulled_turns: 12,
        remote_devices: 1,
    });
    let after_w1 = svc.status().await.state.unwrap();
    assert_eq!(after_w1["phase"], "pulling");
    assert_eq!(after_w1["pullProgress"]["remoteName"], "origin");
    assert_eq!(after_w1["pullProgress"]["stage"], "applying");
    assert_eq!(after_w1["pullProgress"]["completedWaves"], 1);
    assert_eq!(after_w1["pullProgress"]["totalWaves"], 2);
    assert_eq!(after_w1["pullProgress"]["pulledSessions"], 3);
    assert_eq!(after_w1["lastPullSessions"], 3);
    assert_eq!(after_w1["lastPullTurns"], 12);
    assert!(after_w1["lastPullAt"].is_string());
    assert_eq!(pulled_events.lock().unwrap().len(), 1);
    assert_eq!(
        pulled_events.lock().unwrap()[0],
        SyncPulledEvent {
            remote_name: "origin".to_string(),
            pulled_sessions: 3,
            pulled_turns: 12,
            completed_waves: 1,
            total_waves: 2,
        }
    );

    // Duplicate progress with same pulled_sessions=3 does NOT re-emit sync:pulled
    pull_cb(PullProgress {
        stage: "downloading-packs".to_string(),
        completed_waves: 1,
        total_waves: 2,
        completed_objects: 4,
        total_objects: 6,
        downloaded_bytes: 8192,
        total_bytes: 12288,
        pulled_events: 15,
        pulled_sessions: 3,
        pulled_turns: 12,
        remote_devices: 1,
    });
    assert_eq!(pulled_events.lock().unwrap().len(), 1);

    // Wave 2 commits 5 total sessions -> second sync:pulled emitted
    pull_cb(PullProgress {
        stage: "applying".to_string(),
        completed_waves: 2,
        total_waves: 2,
        completed_objects: 6,
        total_objects: 6,
        downloaded_bytes: 12288,
        total_bytes: 12288,
        pulled_events: 28,
        pulled_sessions: 5,
        pulled_turns: 20,
        remote_devices: 2,
    });
    assert_eq!(pulled_events.lock().unwrap().len(), 2);
    assert_eq!(pulled_events.lock().unwrap()[1].pulled_sessions, 5);
    assert_eq!(pulled_events.lock().unwrap()[1].pulled_turns, 20);

    let logs = svc.read_logs_sync(50);
    assert!(
        logs.lines
            .iter()
            .any(|l| l.contains("[pull] remote=origin wave=1/2")),
        "sync.log must log wave 1/2 pull progress: {:?}",
        logs.lines
    );
    assert!(
        logs.lines
            .iter()
            .any(|l| l.contains("[pull] remote=origin wave=2/2")),
        "sync.log must log wave 2/2 pull progress: {:?}",
        logs.lines
    );

    // 4. pulling -> uploading: first PushProgress clears pullProgress & switches phase to uploading
    push_cb(PushProgress {
        remote_name: "origin".to_string(),
        stage: "uploading".to_string(),
        completed_objects: 1,
        total_objects: 2,
        completed_bytes: 1024,
        total_bytes: 2048,
        completed_events: 2,
        total_events: 4,
        wave_index: 1,
        total_waves: 1,
        detail: Some("Uploading wave 1/1".to_string()),
    });
    let during_upload = svc.status().await.state.unwrap();
    assert_eq!(during_upload["phase"], "uploading");
    assert!(
        during_upload["pullProgress"].is_null(),
        "pullProgress must be cleared immediately when transitioning to uploading"
    );
    assert_eq!(during_upload["uploadProgress"]["stage"], "uploading");
    assert_eq!(during_upload["lastPullSessions"], 5);
    assert_eq!(during_upload["lastPullTurns"], 20);

    // 5. uploading -> idle
    let stats = svc
        .finish_manual_remote_sync(
            "origin",
            Ok(&BidirectionalSyncReport {
                pull: PullReport {
                    events_pulled: 28,
                    turns_indexed: 20,
                    heads_advanced: 5,
                    ..PullReport::default()
                },
                ..BidirectionalSyncReport::default()
            }),
        )
        .await;
    assert_eq!(stats.pulled_sessions, 5);
    assert_eq!(stats.pulled_turns, 20);
    // Final sync:pulled should NOT duplicate since wave 2 already emitted 5
    assert_eq!(pulled_events.lock().unwrap().len(), 2);

    let final_state = svc.status().await.state.unwrap();
    assert_eq!(final_state["phase"], "idle");
    assert!(final_state["pullProgress"].is_null());
    assert!(final_state["uploadProgress"].is_null());
    assert!(final_state["activeRemote"].is_null());
    assert_eq!(final_state["lastPullSessions"], 5);
    assert_eq!(final_state["lastPullTurns"], 20);
    assert!(final_state["lastPullAt"].is_string());

    // 6. Manual git_pull path: set_manual_remote_pulling -> finish_manual_remote_pull (without wave callback)
    //    must still emit a final sync:pulled when heads_advanced > 0
    let _manual_pull_gen = svc.set_manual_remote_pulling("origin").await;
    assert_eq!(svc.status().await.state.unwrap()["phase"], "pulling");
    let pull_stats = svc
        .finish_manual_remote_pull(
            "origin",
            Ok(&PullReport {
                events_pulled: 6,
                turns_indexed: 4,
                heads_advanced: 2,
                ..PullReport::default()
            }),
        )
        .await;
    assert_eq!(pull_stats.pulled_sessions, 2);
    assert_eq!(pull_stats.pulled_turns, 4);
    assert_eq!(pulled_events.lock().unwrap().len(), 3);
    assert_eq!(pulled_events.lock().unwrap()[2].pulled_sessions, 2);
    assert_eq!(svc.status().await.state.unwrap()["phase"], "idle");
    assert!(svc.status().await.state.unwrap()["pullProgress"].is_null());
}

#[tokio::test]
async fn sync_phase_reset_guard_and_reload_clear_pull_progress_on_drop_and_panic() {
    use huma_storage::PullProgress;

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let remote_dir = tmp.path().join("remote-guard");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(
        paths.clone(),
        AdapterEnv::with_home(&home),
    ));
    engine
        .init_huma(None, Some("dev-pull-guard"), Some("Pull Guard Mac"))
        .await
        .expect("init_huma");
    upsert_remote(
        &paths,
        UpsertRemoteParams {
            name: "origin".to_string(),
            mode: "add".to_string(),
            provider: "local-folder".to_string(),
            url: remote_dir.to_string_lossy().into_owned(),
            set_as_default: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect("upsert remote");

    let svc = Arc::new(SyncService::new(paths.clone(), Arc::clone(&engine)));

    // 1. Armed guard dropped early (e.g. early return / cancellation) clears pullProgress & phase
    let gen1 = svc.set_manual_remote_pulling("origin").await;
    let pull_cb1 = svc.make_pull_progress_callback("origin".to_string(), gen1);
    pull_cb1(PullProgress {
        stage: "downloading-packs".to_string(),
        completed_waves: 1,
        total_waves: 4,
        completed_objects: 10,
        total_objects: 40,
        downloaded_bytes: 1024,
        total_bytes: 4096,
        pulled_events: 10,
        pulled_sessions: 2,
        pulled_turns: 5,
        remote_devices: 1,
    });
    assert_eq!(svc.status().await.state.unwrap()["phase"], "pulling");
    assert!(!svc.status().await.state.unwrap()["pullProgress"].is_null());

    {
        let _guard = svc.phase_reset_guard(Some("origin".to_string()));
    }
    let after_drop = svc.status().await.state.unwrap();
    assert_eq!(after_drop["phase"], "idle");
    assert!(after_drop["pullProgress"].is_null());
    assert!(after_drop["activeRemote"].is_null());

    // Stale callback from prior generation must be ignored after guard drop
    pull_cb1(PullProgress {
        stage: "applying".to_string(),
        completed_waves: 2,
        total_waves: 4,
        ..PullProgress::default()
    });
    let after_stale = svc.status().await.state.unwrap();
    assert_eq!(after_stale["phase"], "idle");
    assert!(after_stale["pullProgress"].is_null());

    // 2. Armed guard dropped during panic unwind clears pullProgress & transitions to error
    let gen2 = svc.set_manual_remote_pulling("origin").await;
    let pull_cb2 = svc.make_pull_progress_callback("origin".to_string(), gen2);
    pull_cb2(PullProgress {
        stage: "downloading-wal".to_string(),
        completed_waves: 0,
        total_waves: 3,
        ..PullProgress::default()
    });
    let guard = svc.phase_reset_guard(Some("origin".to_string()));
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _held = guard;
        panic!("simulated pull panic");
    }));
    assert!(caught.is_err());
    let after_panic = svc.status().await.state.unwrap();
    assert_eq!(after_panic["phase"], "error");
    assert!(after_panic["pullProgress"].is_null());
    assert!(after_panic["activeRemote"].is_null());
    assert!(after_panic["lastError"].is_string());

    // 3. reload_config_from_disk heals a stale "pulling" phase when no remote sync is in flight
    let gen3 = svc.set_manual_remote_pulling("origin").await;
    let pull_cb3 = svc.make_pull_progress_callback("origin".to_string(), gen3);
    pull_cb3(PullProgress {
        stage: "downloading-packs".to_string(),
        completed_waves: 1,
        total_waves: 2,
        ..PullProgress::default()
    });
    assert_eq!(svc.status().await.state.unwrap()["phase"], "pulling");
    svc.reload_config_from_disk().await;
    let after_reload = svc.status().await.state.unwrap();
    assert_eq!(after_reload["phase"], "idle");
    assert!(after_reload["pullProgress"].is_null());
    assert!(after_reload["activeRemote"].is_null());
}

#[tokio::test]
async fn end_to_end_pull_tracks_remote_sessions_remote_devices_origin_device_id_and_events() {
    use crate::types::SyncPulledEvent;
    use huma_core::dlp::DefaultDlpScanner;
    use huma_core::fingerprint::ProjectIdentity;
    use huma_core::ids::{HarnessId, ProjectId};
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{ProjectKind, SnapshotKind, TurnRole, TurnStatus, TurnType};
    use huma_core::traits::DlpPolicy;

    let tmp = TempDir::new().expect("tempdir");
    let home_a = tmp.path().join("home-a");
    let home_b = tmp.path().join("home-b");
    let home_c = tmp.path().join("home-c");
    let remote_dir = tmp.path().join("shared-remote");
    fs::create_dir_all(&home_a).unwrap();
    fs::create_dir_all(&home_b).unwrap();
    fs::create_dir_all(&home_c).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();

    let proj = ProjectIdentity {
        project_id: ProjectId::new("git-12345678abcdef90").unwrap(),
        name: "multi-device-proj".to_string(),
        kind: ProjectKind::Git,
        root_path: None,
        git_root_commit: Some("12345678abcdef9012345678abcdef9012345678".to_string()),
        git_remote_url: Some("github.com/huma-test/multi-device".to_string()),
        raw_git_remote_url: None,
        code_commit_sha: None,
        code_branch: None,
    };
    let dlp = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    // Helper to initialize a device & mount shared remote
    async fn setup_device(
        home: &std::path::Path,
        device_id: &str,
        remote_dir: &std::path::Path,
    ) -> (HumaPaths, Arc<V2Engine>) {
        let paths = HumaPaths::from_home(home.join(".huma"));
        let engine = Arc::new(V2Engine::with_adapter_env(
            paths.clone(),
            AdapterEnv::with_home(home),
        ));
        engine
            .init_huma(None, Some(device_id), Some(device_id))
            .await
            .expect("init_huma");
        upsert_remote(
            &paths,
            UpsertRemoteParams {
                name: "origin".to_string(),
                mode: "add".to_string(),
                provider: "local-folder".to_string(),
                url: remote_dir.to_string_lossy().into_owned(),
                set_as_default: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("upsert remote");
        (paths, engine)
    }

    let (paths_a, engine_a) = setup_device(&home_a, "dev-mac-a", &remote_dir).await;
    let (paths_b, engine_b) = setup_device(&home_b, "dev-linux-b", &remote_dir).await;
    let (paths_c, engine_c) = setup_device(&home_c, "dev-local-c", &remote_dir).await;

    // Device A ingests 2 sessions and pushes
    {
        let (db_a, cas_a, clock_a) = engine_a.open_store().unwrap();
        for idx in 1..=2usize {
            ingest_exported_session(
                &IngestRequest {
                    device_id: "dev-mac-a".to_string(),
                    harness: HarnessId::ClaudeCode,
                    conversation_id: Some(format!("conv-a-{idx}")),
                    title: format!("Mac A Session #{idx}"),
                    project_identity_override: Some(proj.clone()),
                    created_at: format!("2026-12-05T01:0{idx}:00Z"),
                    updated_at: format!("2026-12-05T01:0{idx}:10Z"),
                    turns: vec![IngestTurn {
                        step_index: Some(0),
                        role: TurnRole::User,
                        turn_type: TurnType::Message,
                        content: format!("Hello from Mac A session {idx}"),
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: format!("2026-12-05T01:0{idx}:05Z"),
                        metadata: None,
                    }],
                    artifacts: Vec::new(),
                    snapshot_kind: SnapshotKind::HeadLatest,
                    ..Default::default()
                },
                &db_a,
                cas_a.as_ref(),
                &clock_a,
                &dlp,
                &policy,
            )
            .expect("ingest A");
        }
        crate::remotes::push_remote(&paths_a, &engine_a, Some("origin"))
            .await
            .expect("push A");
    }

    // Device B ingests 1 session and pushes
    {
        let (db_b, cas_b, clock_b) = engine_b.open_store().unwrap();
        ingest_exported_session(
            &IngestRequest {
                device_id: "dev-linux-b".to_string(),
                harness: HarnessId::Codex,
                conversation_id: Some("conv-b-1".to_string()),
                title: "Linux B Session #1".to_string(),
                project_identity_override: Some(proj.clone()),
                created_at: "2026-12-05T02:00:00Z".to_string(),
                updated_at: "2026-12-05T02:00:10Z".to_string(),
                turns: vec![IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "Hello from Linux B".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-05T02:00:05Z".to_string(),
                    metadata: None,
                }],
                artifacts: Vec::new(),
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db_b,
            cas_b.as_ref(),
            &clock_b,
            &dlp,
            &policy,
        )
        .expect("ingest B");
        crate::remotes::push_remote(&paths_b, &engine_b, Some("origin"))
            .await
            .expect("push B");
    }

    // Device C has 1 local session before pulling
    {
        let (db_c, cas_c, clock_c) = engine_c.open_store().unwrap();
        ingest_exported_session(
            &IngestRequest {
                device_id: "dev-local-c".to_string(),
                harness: HarnessId::GeminiCli,
                conversation_id: Some("conv-c-local".to_string()),
                title: "Local C Session".to_string(),
                project_identity_override: Some(proj.clone()),
                created_at: "2026-12-05T03:00:00Z".to_string(),
                updated_at: "2026-12-05T03:00:10Z".to_string(),
                turns: vec![IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "Local turn on Device C".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-05T03:00:05Z".to_string(),
                    metadata: None,
                }],
                artifacts: Vec::new(),
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db_c,
            cas_c.as_ref(),
            &clock_c,
            &dlp,
            &policy,
        )
        .expect("ingest C");
    }

    assert_eq!(engine_c.count_remote_sessions().unwrap(), (0, 0));

    let svc_c = Arc::new(SyncService::new(paths_c.clone(), Arc::clone(&engine_c)));
    let init_state = svc_c.status().await.state.unwrap();
    assert_eq!(init_state["remoteSessionsCount"].as_u64(), Some(0));
    assert_eq!(init_state["remoteDevicesCount"].as_u64(), Some(0));

    let state_events = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let state_cb = Arc::clone(&state_events);
    svc_c.set_state_change_callback(Arc::new(move |rep| {
        if let Some(st) = rep.state {
            state_cb.lock().unwrap().push(st);
        }
    }));
    let pulled_events = Arc::new(std::sync::Mutex::new(Vec::<SyncPulledEvent>::new()));
    let pulled_cb = Arc::clone(&pulled_events);
    svc_c.set_sync_pulled_callback(Arc::new(move |ev| {
        pulled_cb.lock().unwrap().push(ev);
    }));

    // Run bidirectional sync on Device C -> pulls 3 remote sessions from 2 devices + pushes local C session
    let res = svc_c
        .sync_now(Some("origin".to_string()), Some(true))
        .await
        .expect("Device C sync_now");
    assert!(res.completed);

    // Must have observed `"pulling"` phase during sync
    {
        let evs = state_events.lock().unwrap();
        assert!(
            evs.iter().any(|s| s["phase"] == "pulling"),
            "sync_now must transition through phase=\"pulling\""
        );
        assert!(
            evs.iter()
                .any(|s| s["phase"] == "pulling" && s["pullProgress"].is_object()),
            "sync_now must emit non-null pullProgress while pulling"
        );
    }

    // Must have emitted `sync:pulled` live event
    {
        let pevs = pulled_events.lock().unwrap();
        assert!(
            !pevs.is_empty(),
            "sync:pulled event must fire when remote sessions are pulled"
        );
        let last_ev = pevs.last().unwrap();
        assert_eq!(last_ev.remote_name, "origin");
        assert_eq!(last_ev.pulled_sessions, 3);
        assert!(last_ev.pulled_turns >= 3);
    }

    // Fast SQLite aggregation & DaemonState counts must accurately reflect 3 remote sessions / 2 remote devices
    assert_eq!(engine_c.count_remote_sessions().unwrap(), (3, 2));
    let final_state = svc_c.status().await.state.unwrap();
    assert_eq!(final_state["phase"], "idle");
    assert!(final_state["pullProgress"].is_null());
    assert!(final_state["uploadProgress"].is_null());
    assert!(final_state["lastPullAt"].is_string());
    assert_eq!(final_state["lastPullSessions"].as_u64(), Some(3));
    assert!(final_state["lastPullTurns"].as_u64().unwrap_or(0) >= 3);
    assert_eq!(final_state["remoteSessionsCount"].as_u64(), Some(3));
    assert_eq!(final_state["remoteDevicesCount"].as_u64(), Some(2));
    assert_eq!(final_state["trackedSessionsCount"].as_u64(), Some(4));

    // list_sessions must include `originDeviceId` on every session summary
    let listed = engine_c
        .list_sessions(None, None, false, true)
        .await
        .expect("list_sessions on C");
    assert_eq!(listed.sessions.len(), 4);
    let mut origin_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for s in &listed.sessions {
        let origin = s["originDeviceId"]
            .as_str()
            .expect("each session summary must include originDeviceId")
            .to_string();
        *origin_counts.entry(origin).or_insert(0) += 1;
    }
    assert_eq!(origin_counts.get("dev-mac-a").copied(), Some(2));
    assert_eq!(origin_counts.get("dev-linux-b").copied(), Some(1));
    assert_eq!(origin_counts.get("dev-local-c").copied(), Some(1));

    // Fresh SyncService startup & reload_config_from_disk must immediately populate remote counts
    let svc_c2 = Arc::new(SyncService::new(paths_c.clone(), Arc::clone(&engine_c)));
    let startup_state = svc_c2.status().await.state.unwrap();
    assert_eq!(startup_state["remoteSessionsCount"].as_u64(), Some(3));
    assert_eq!(startup_state["remoteDevicesCount"].as_u64(), Some(2));
    svc_c2.reload_config_from_disk().await;
    let reloaded_state = svc_c2.status().await.state.unwrap();
    assert_eq!(reloaded_state["remoteSessionsCount"].as_u64(), Some(3));
    assert_eq!(reloaded_state["remoteDevicesCount"].as_u64(), Some(2));
}

// ---------------------------------------------------------------------------
// Per-Agent Auto-Mirroring (`harnesses.<slug>.autoMirror`, v2.2.0)
// ---------------------------------------------------------------------------

fn write_sample_codex_rollout(
    home: &std::path::Path,
    project_dir: &std::path::Path,
    session_uuid: &str,
    turns: &[(&str, &str, &str)], // (role: "user" | "assistant", text, iso_ts)
) -> std::path::PathBuf {
    let dir = home
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("12")
        .join("05");
    fs::create_dir_all(&dir).expect("create codex sessions dir");
    let file = dir.join(format!("rollout-2026-12-05T10-00-00-{session_uuid}.jsonl"));
    let cwd_str = project_dir.to_string_lossy().into_owned();
    let mut lines = vec![serde_json::to_string(&json!({
        "timestamp": "2026-12-05T10:00:00.000Z",
        "type": "session_meta",
        "payload": {
            "id": session_uuid,
            "cwd": cwd_str,
            "originator": "codex_cli_rs",
            "cli_version": "0.1.0",
        }
    }))
    .unwrap()];

    for (role, text, ts) in turns {
        let content_type = if *role == "user" {
            "input_text"
        } else {
            "output_text"
        };
        lines.push(
            serde_json::to_string(&json!({
                "timestamp": ts,
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": role,
                    "content": [{ "type": content_type, "text": text }],
                }
            }))
            .unwrap(),
        );
    }
    fs::write(&file, format!("{}\n", lines.join("\n"))).expect("write codex rollout");
    file
}

fn find_files_with_ext(root: &std::path::Path, ext: &str) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if !root.is_dir() {
        return out;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().and_then(|e| e.to_str()) == Some(ext) {
                    out.push(p);
                }
            }
        }
    }
    out.sort();
    out
}

fn count_outbox_rows(db: &huma_core::db::V2Database) -> i64 {
    db.with_read_connection(|conn| {
        let count: i64 =
            conn.query_row("SELECT COUNT(*) FROM outbox_events", [], |r| r.get(0))?;
        Ok(count)
    })
    .expect("count outbox_events")
}

#[test]
fn set_harness_auto_mirror_persists_defaults_preserves_unknown_keys_and_rejects_invalid() {
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);
    let fake_home = _tmp.path().join("fake-home");
    fs::create_dir_all(fake_home.join(".claude").join("projects")).unwrap();
    fs::create_dir_all(fake_home.join(".gemini").join("antigravity").join("conversations"))
        .unwrap();

    // Defaults to `same-harness` for native-capable harnesses and `off` for handoff-only harnesses
    let before = detect_harnesses_in_home(&paths, &fake_home);
    let cc_before = before
        .harnesses
        .iter()
        .find(|h| h.harness == "claude-code")
        .expect("claude-code entry");
    assert!(cc_before.auto_mirror);
    assert_eq!(cc_before.auto_mirror_mode, AutoMirrorMode::SameHarness);
    assert!(cc_before.supports_cross_agent_mirror);
    assert!(cc_before.supports_native_auto_mirror);
    assert!(!cc_before.pending_antigravity_restart);
    assert_eq!(cc_before.mirrored_sessions_count, 0);

    let ag_before = before
        .harnesses
        .iter()
        .find(|h| h.harness == "antigravity")
        .expect("antigravity entry");
    assert!(ag_before.auto_mirror);
    assert_eq!(ag_before.auto_mirror_mode, AutoMirrorMode::SameHarness);
    assert!(!ag_before.supports_cross_agent_mirror);
    assert!(ag_before.supports_native_auto_mirror);

    let cline_before = before
        .harnesses
        .iter()
        .find(|h| h.harness == "cline")
        .expect("cline entry");
    assert!(!cline_before.auto_mirror);
    assert_eq!(cline_before.auto_mirror_mode, AutoMirrorMode::Off);
    assert!(!cline_before.supports_native_auto_mirror);

    let initial_enabled = list_auto_mirror_enabled_harnesses(&paths);
    assert!(initial_enabled.iter().any(|h| h == "claude-code"));
    assert!(initial_enabled.iter().any(|h| h == "antigravity"));
    assert!(!initial_enabled.iter().any(|h| h == "cline"));
    assert!(!initial_enabled.iter().any(|h| h == "claude-desktop"));

    // Capability matrix sanity checks
    assert!(supports_native_auto_mirror("antigravity"));
    assert!(supports_native_auto_mirror("agy-cli"));
    assert!(!supports_cross_agent_mirror("antigravity"));
    assert!(!supports_cross_agent_mirror("agy-cli"));
    assert!(requires_native_binary_mirror("antigravity"));
    assert!(requires_native_binary_mirror("agy-cli"));
    assert_eq!(
        compatible_same_harnesses("antigravity"),
        &["antigravity", "agy-cli"]
    );
    assert_eq!(compatible_same_harnesses("agy-cli"), &["agy-cli"]);
    for cross in [
        "claude-code",
        "codex",
        "gemini-cli",
        "opencode",
        "pi",
        "pi-desktop",
        "kimi",
        "workbuddy",
        "cursor",
        "zcode",
    ] {
        assert!(
            supports_cross_agent_mirror(cross),
            "{cross} must support cross-agent mirroring"
        );
        assert!(supports_native_auto_mirror(cross));
    }
    for handoff_only in [
        "claude-desktop",
        "cline",
        "devin",
        "droid",
        "hermes",
        "t3code",
        "manual",
    ] {
        assert!(
            !supports_cross_agent_mirror(handoff_only),
            "{handoff_only} must NOT advertise cross-agent native mirroring"
        );
        assert!(!supports_native_auto_mirror(handoff_only));
    }

    // Legacy boolean wrapper enables CrossAgent on claude-code & SameHarness on antigravity,
    // persisting both `autoMirrorMode` and `autoMirror` while preserving unknown config keys
    let updated = set_harness_auto_mirror(&paths, "claude-code", true).expect("enable cc mirror");
    assert_eq!(updated["harnesses"]["claude-code"]["autoMirror"], Value::Bool(true));
    assert_eq!(
        updated["harnesses"]["claude-code"]["autoMirrorMode"],
        json!("cross-agent")
    );
    assert_eq!(
        updated["unknownTopLevelObject"]["nestedKey"],
        json!(42),
        "unknown top-level keys must be preserved"
    );

    let updated_ag =
        set_harness_auto_mirror(&paths, "antigravity", true).expect("enable ag mirror");
    assert_eq!(
        updated_ag["harnesses"]["antigravity"]["autoMirror"],
        Value::Bool(true)
    );
    assert_eq!(
        updated_ag["harnesses"]["antigravity"]["autoMirrorMode"],
        json!("same-harness")
    );
    assert_eq!(
        updated_ag["harnesses"]["antigravity"]["dataDir"],
        json!("/tmp/ag"),
        "existing harness metadata keys must be preserved"
    );
    assert_eq!(
        get_harness_auto_mirror_mode(&paths, "claude-code"),
        AutoMirrorMode::CrossAgent
    );
    assert_eq!(
        get_harness_auto_mirror_mode(&paths, "antigravity"),
        AutoMirrorMode::SameHarness
    );

    // Disabling a harness excludes it from active auto-mirror targets even if autoMirror == true
    set_harness_enabled(&paths, "antigravity", false).expect("disable antigravity");
    assert!(!list_auto_mirror_enabled_harnesses(&paths)
        .iter()
        .any(|h| h == "antigravity"));
    assert_eq!(
        get_harness_auto_mirror_mode(&paths, "antigravity"),
        AutoMirrorMode::Off
    );

    // Reloaded detection reflects persisted autoMirrorMode + autoMirror flags
    let after = detect_harnesses_in_home(&paths, &fake_home);
    let cc_after = after
        .harnesses
        .iter()
        .find(|h| h.harness == "claude-code")
        .unwrap();
    assert!(cc_after.auto_mirror);
    assert_eq!(cc_after.auto_mirror_mode, AutoMirrorMode::CrossAgent);

    // Toggling back off persists cleanly (`autoMirrorMode: "off"`, `autoMirror: false`)
    let off = set_harness_auto_mirror(&paths, "claude-code", false).expect("disable cc mirror");
    assert_eq!(off["harnesses"]["claude-code"]["autoMirror"], Value::Bool(false));
    assert_eq!(off["harnesses"]["claude-code"]["autoMirrorMode"], json!("off"));
    assert!(!list_auto_mirror_enabled_harnesses(&paths)
        .iter()
        .any(|h| h == "claude-code"));

    // Invalid harness slug is rejected
    let err = set_harness_auto_mirror(&paths, "nonexistent-agent", true)
        .expect_err("invalid harness must fail");
    assert_eq!(err.code, "INVALID_INPUT");
}

#[tokio::test]
async fn auto_mirror_disabled_writes_nothing_to_disk() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let project_dir = home.join("code").join("disabled-mirror-app");
    fs::create_dir_all(&project_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-mirror-off"), Some("Mirror Off Mac"))
        .await
        .expect("init_huma");

    let codex_uuid = "11111111-2222-4333-8444-555555555551";
    write_sample_codex_rollout(
        &home,
        &project_dir,
        codex_uuid,
        &[
            ("user", "Build a rate limiter", "2026-12-05T10:00:01.000Z"),
            (
                "assistant",
                "Here is a token bucket implementation.",
                "2026-12-05T10:00:05.000Z",
            ),
        ],
    );

    let batch = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .expect("ingest codex");
    assert_eq!(batch.created, 1);

    // Default `same-harness` must NOT cross-agent mirror Codex into Claude Code, AND explicit
    // `off` must write nothing even if remote same-harness sessions exist.
    set_harness_auto_mirror_mode(&paths, "claude-code", AutoMirrorMode::Off).unwrap();
    set_harness_auto_mirror_mode(&paths, "codex", AutoMirrorMode::Off).unwrap();
    let report_all = engine
        .run_auto_mirror_pass(None, DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("run pass none");
    assert_eq!(report_all.mirrored_count, 0);
    assert_eq!(report_all.skipped_count, 0);
    assert_eq!(report_all.failed_count, 0);
    assert!(report_all.by_harness.is_empty());

    let report_cc = engine
        .run_auto_mirror_pass(Some("claude-code"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("run pass claude-code");
    assert_eq!(report_cc.mirrored_count, 0);
    assert!(
        find_files_with_ext(&home.join(".claude").join("projects"), "jsonl").is_empty(),
        "no Claude Code JSONL files may be written when autoMirrorMode is off"
    );
}

#[tokio::test]
async fn auto_mirror_codex_to_claude_code_e2e_zero_echo_and_user_continuation() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let project_dir = home.join("code").join("cross-agent-app");
    fs::create_dir_all(&project_dir).unwrap();
    fs::create_dir_all(home.join(".claude").join("projects")).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-mirror-e2e"), Some("Mirror E2E Mac"))
        .await
        .expect("init_huma");

    let codex_uuid = "22222222-3333-4444-8555-666666666662";
    let codex_file = write_sample_codex_rollout(
        &home,
        &project_dir,
        codex_uuid,
        &[
            (
                "user",
                "Design an OAuth PKCE flow for Huma desktop",
                "2026-12-05T11:00:01.000Z",
            ),
            (
                "assistant",
                "Use S256 code_challenge with a local loopback callback.",
                "2026-12-05T11:00:05.000Z",
            ),
        ],
    );

    let ingest1 = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .expect("initial ingest");
    assert_eq!(ingest1.created, 1);

    let (db, _, _) = engine.open_store().expect("open_store");
    assert_eq!(db.count_sessions(None).unwrap(), 1);
    let orig_session = db
        .list_sessions(&huma_core::db::SessionListFilter::default())
        .unwrap()
        .pop()
        .expect("original session")
        .session;
    let orig_heads = db.list_heads(orig_session.session_id).unwrap();
    assert_eq!(orig_heads.len(), 1);
    let orig_codex_head_id = orig_heads[0].head_id.clone();
    let outbox_before_mirror = count_outbox_rows(&db);

    // Enable autoMirror on Claude Code and run pass
    set_harness_auto_mirror(&paths, "claude-code", true).expect("enable claude-code autoMirror");

    let mirror_rep = engine
        .run_auto_mirror_pass(None, DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("run auto-mirror pass");
    assert_eq!(mirror_rep.mirrored_count, 1);
    assert_eq!(mirror_rep.failed_count, 0);
    assert_eq!(mirror_rep.by_harness.get("claude-code").copied(), Some(1));

    // Native Claude Code JSONL file must exist under ~/.claude/projects/
    let cc_files = find_files_with_ext(&home.join(".claude").join("projects"), "jsonl");
    assert_eq!(cc_files.len(), 1, "expected exactly 1 mirrored Claude Code JSONL");
    let cc_file = &cc_files[0];
    let cc_raw = fs::read_to_string(cc_file).expect("read mirrored cc jsonl");
    assert!(cc_raw.contains("Design an OAuth PKCE flow for Huma desktop"));
    assert!(cc_raw.contains("Use S256 code_challenge with a local loopback callback."));

    // AutoMirrorRecord & counts must be stored in SQLite and reflected in detect_harnesses
    let mirrored_conv_id = cc_file
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let rec = db
        .find_auto_mirror_by_target_conv("claude-code", &mirrored_conv_id)
        .expect("find_auto_mirror_by_target_conv")
        .expect("auto mirror record must exist");
    assert_eq!(rec.source_session_id, orig_session.session_id.to_string());
    assert_eq!(rec.source_head_id, orig_codex_head_id.as_str());
    assert_eq!(rec.target_turn_count, 2);

    let counts = db.count_auto_mirrored_by_harness().unwrap();
    assert_eq!(counts.get("claude-code").copied(), Some(1));

    let detected = engine.detect_harnesses().await;
    let cc_det = detected
        .harnesses
        .iter()
        .find(|h| h.harness == "claude-code")
        .expect("claude-code in detect_harnesses");
    assert!(cc_det.auto_mirror);
    assert!(cc_det.supports_cross_agent_mirror);
    assert_eq!(cc_det.mirrored_sessions_count, 1);
    let ag_det = detected
        .harnesses
        .iter()
        .find(|h| h.harness == "antigravity")
        .expect("antigravity in detect_harnesses");
    assert!(!ag_det.supports_cross_agent_mirror);

    // ECHO-LOOP SAFETY: re-running ingest_sessions (both force=false AND force=true) must
    // produce ZERO duplicate sessions and ZERO new outbox events!
    for force_flag in [false, true] {
        let echo_ingest = engine
            .ingest_sessions(IngestSessionsParams {
                all: true,
                force: force_flag,
                ..Default::default()
            })
            .await
            .expect("echo ingest pass");
        assert_eq!(echo_ingest.created, 0, "force={force_flag}: must create 0 sessions");
        assert_eq!(echo_ingest.updated, 0, "force={force_flag}: must update 0 sessions");
        assert_eq!(
            db.count_sessions(None).unwrap(),
            1,
            "force={force_flag}: still 1 logical session"
        );
        assert_eq!(
            count_outbox_rows(&db),
            outbox_before_mirror,
            "force={force_flag}: 0 redundant outbox events allowed"
        );
    }

    // Second auto-mirror pass is a clean no-op
    let mirror_rep2 = engine
        .run_auto_mirror_pass(None, DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("second mirror pass");
    assert_eq!(mirror_rep2.mirrored_count, 0);
    assert_eq!(mirror_rep2.failed_count, 0);

    // USER CONTINUATION: append a genuine 3rd turn to the mirrored Claude Code JSONL!
    let turn3_uuid = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeee3";
    let turn3_line = serde_json::to_string(&json!({
        "parentUuid": Value::Null,
        "isSidechain": false,
        "userType": "external",
        "cwd": project_dir.to_string_lossy(),
        "sessionId": mirrored_conv_id,
        "version": "2.0.0",
        "type": "user",
        "uuid": turn3_uuid,
        "timestamp": "2026-12-05T11:05:00.000Z",
        "message": {
            "role": "user",
            "content": "Now add refresh-token rotation tests in Claude Code."
        }
    }))
    .unwrap();
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(cc_file).unwrap();
        writeln!(f, "{turn3_line}").unwrap();
    }

    let cont_ingest = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            force: false,
            ..Default::default()
        })
        .await
        .expect("continuation ingest");
    assert_eq!(cont_ingest.created, 0, "must attach to existing session, not create duplicate");
    assert_eq!(cont_ingest.updated, 1);
    assert_eq!(cont_ingest.total_turns_added, 1);

    // Still 1 logical session, now with 2 heads: untouched Codex head + new Claude Code fork head
    assert_eq!(db.count_sessions(None).unwrap(), 1);
    let heads_after_cont = db.list_heads(orig_session.session_id).unwrap();
    assert_eq!(heads_after_cont.len(), 2);
    let codex_head = heads_after_cont
        .iter()
        .find(|h| h.head_id == orig_codex_head_id)
        .expect("original codex head intact");
    assert_eq!(codex_head.harness, huma_core::ids::HarnessId::Codex);
    assert_eq!(codex_head.turn_count, 2);

    let cc_head = heads_after_cont
        .iter()
        .find(|h| h.harness == huma_core::ids::HarnessId::ClaudeCode)
        .expect("new claude-code continuation head");
    assert_eq!(
        cc_head.forked_from.as_ref().map(|f| f.head_id.as_str()),
        Some(orig_codex_head_id.as_str())
    );
    assert_eq!(cc_head.turn_count, 3);
    let cc_chain = db
        .get_head_turn_chain(orig_session.session_id, &cc_head.head_id)
        .unwrap();
    assert_eq!(cc_chain.len(), 3);
    assert!(cc_chain[2]
        .content
        .contains("Now add refresh-token rotation tests in Claude Code."));

    // Re-ingesting without further edits produces 0 new turns & 0 new outbox events
    let outbox_after_cont1 = count_outbox_rows(&db);
    let noop_after_cont = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            force: true,
            ..Default::default()
        })
        .await
        .expect("noop after continuation");
    assert_eq!(noop_after_cont.created, 0);
    assert_eq!(noop_after_cont.updated, 0);
    assert_eq!(count_outbox_rows(&db), outbox_after_cont1);

    // Second continuation turn in Claude Code reuses the SAME continuation head (still 2 heads, 4 turns)
    let turn4_line = serde_json::to_string(&json!({
        "parentUuid": turn3_uuid,
        "isSidechain": false,
        "userType": "external",
        "cwd": project_dir.to_string_lossy(),
        "sessionId": mirrored_conv_id,
        "version": "2.0.0",
        "type": "assistant",
        "uuid": "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeee4",
        "timestamp": "2026-12-05T11:06:00.000Z",
        "message": {
            "role": "assistant",
            "content": "Added unit tests covering token rotation."
        }
    }))
    .unwrap();
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(cc_file).unwrap();
        writeln!(f, "{turn4_line}").unwrap();
    }
    let cont_ingest2 = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .expect("second continuation ingest");
    assert_eq!(cont_ingest2.created, 0);
    assert_eq!(cont_ingest2.total_turns_added, 1);
    assert_eq!(db.count_sessions(None).unwrap(), 1);
    assert_eq!(db.list_heads(orig_session.session_id).unwrap().len(), 2);
    let cc_chain2 = db
        .get_head_turn_chain(orig_session.session_id, &cc_head.head_id)
        .unwrap();
    assert_eq!(cc_chain2.len(), 4);

    // OVERWRITE PROTECTION: even if the original Codex session advances, auto-mirror must NEVER
    // clobber the user-continued Claude Code file!
    let _ = codex_file;
    write_sample_codex_rollout(
        &home,
        &project_dir,
        codex_uuid,
        &[
            (
                "user",
                "Design an OAuth PKCE flow for Huma desktop",
                "2026-12-05T11:00:01.000Z",
            ),
            (
                "assistant",
                "Use S256 code_challenge with a local loopback callback.",
                "2026-12-05T11:00:05.000Z",
            ),
            (
                "user",
                "Later update on Codex side",
                "2026-12-05T11:10:00.000Z",
            ),
        ],
    );
    let codex_adv = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            force: true,
            ..Default::default()
        })
        .await
        .expect("advance codex");
    assert_eq!(codex_adv.updated, 1);

    let post_cont_mirror = engine
        .run_auto_mirror_pass(Some("claude-code"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("mirror after continuation");
    assert_eq!(post_cont_mirror.mirrored_count, 0);
    let cc_after_raw = fs::read_to_string(cc_file).expect("read cc jsonl after advance");
    assert!(cc_after_raw.contains("Now add refresh-token rotation tests in Claude Code."));
    assert!(cc_after_raw.contains("Added unit tests covering token rotation."));
}

#[tokio::test]
async fn auto_mirror_updates_unmodified_mirror_and_protects_uningested_local_edits() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let project_dir = home.join("code").join("update-mirror-app");
    fs::create_dir_all(&project_dir).unwrap();
    fs::create_dir_all(home.join(".claude").join("projects")).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-mirror-upd"), Some("Mirror Update Mac"))
        .await
        .expect("init_huma");

    let codex_uuid = "33333333-4444-4555-8666-777777777773";
    write_sample_codex_rollout(
        &home,
        &project_dir,
        codex_uuid,
        &[
            ("user", "Initial question", "2026-12-05T12:00:01.000Z"),
            ("assistant", "Initial answer", "2026-12-05T12:00:05.000Z"),
        ],
    );
    engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .unwrap();

    set_harness_auto_mirror(&paths, "claude-code", true).unwrap();
    let rep1 = engine
        .run_auto_mirror_pass(Some("claude-code"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .unwrap();
    assert_eq!(rep1.mirrored_count, 1);

    let cc_files = find_files_with_ext(&home.join(".claude").join("projects"), "jsonl");
    assert_eq!(cc_files.len(), 1);
    let cc_file = cc_files[0].clone();
    let conv_id = cc_file.file_stem().unwrap().to_string_lossy().into_owned();

    // 1. Source advances while mirrored file is UNMODIFIED -> Huma safely updates its own mirror!
    write_sample_codex_rollout(
        &home,
        &project_dir,
        codex_uuid,
        &[
            ("user", "Initial question", "2026-12-05T12:00:01.000Z"),
            ("assistant", "Initial answer", "2026-12-05T12:00:05.000Z"),
            ("user", "Follow-up from Codex", "2026-12-05T12:02:00.000Z"),
        ],
    );
    engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            force: true,
            ..Default::default()
        })
        .await
        .unwrap();

    let rep2 = engine
        .run_auto_mirror_pass(Some("claude-code"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .unwrap();
    assert_eq!(rep2.mirrored_count, 1);
    assert_eq!(rep2.failed_count, 0);
    let updated_raw = fs::read_to_string(&cc_file).unwrap();
    assert!(updated_raw.contains("Follow-up from Codex"));

    let (db, _, _) = engine.open_store().unwrap();
    let rec2 = db
        .find_auto_mirror_by_target_conv("claude-code", &conv_id)
        .unwrap()
        .unwrap();
    assert_eq!(rec2.target_turn_count, 3);

    // 2. Now user edits Claude Code locally (WITHOUT running ingest yet!), and Codex ALSO advances ->
    //    live probe in run_auto_mirror_pass MUST detect local edits and skip overwriting!
    {
        use std::io::Write;
        let local_turn = serde_json::to_string(&json!({
            "parentUuid": Value::Null,
            "isSidechain": false,
            "userType": "external",
            "cwd": project_dir.to_string_lossy(),
            "sessionId": conv_id,
            "version": "2.0.0",
            "type": "user",
            "uuid": "bbbbbbbb-cccc-4ddd-8eee-fffffffffff9",
            "timestamp": "2026-12-05T12:03:00.000Z",
            "message": {
                "role": "user",
                "content": "Un-ingested precious local user edit!"
            }
        }))
        .unwrap();
        let mut f = fs::OpenOptions::new().append(true).open(&cc_file).unwrap();
        writeln!(f, "{local_turn}").unwrap();
    }

    write_sample_codex_rollout(
        &home,
        &project_dir,
        codex_uuid,
        &[
            ("user", "Initial question", "2026-12-05T12:00:01.000Z"),
            ("assistant", "Initial answer", "2026-12-05T12:00:05.000Z"),
            ("user", "Follow-up from Codex", "2026-12-05T12:02:00.000Z"),
            (
                "assistant",
                "New Codex reply that must not clobber Claude Code",
                "2026-12-05T12:04:00.000Z",
            ),
        ],
    );
    // Ingest ONLY codex so Claude Code's local edit is NOT ingested yet
    engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            harness: Some("codex".to_string()),
            force: true,
            ..Default::default()
        })
        .await
        .unwrap();

    let rep3 = engine
        .run_auto_mirror_pass(Some("claude-code"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .unwrap();
    assert_eq!(rep3.mirrored_count, 0);
    assert_eq!(rep3.skipped_count, 1);
    assert_eq!(rep3.failed_count, 0);
    let preserved = fs::read_to_string(&cc_file).unwrap();
    assert!(
        preserved.contains("Un-ingested precious local user edit!"),
        "local un-ingested user edit must never be overwritten"
    );

    // 3. Handoff-only adapter (`cline`) with autoMirror=true must safely skip and never fail
    set_harness_auto_mirror(&paths, "cline", true).unwrap();
    let cline_rep = engine
        .run_auto_mirror_pass(Some("cline"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .unwrap();
    assert_eq!(cline_rep.mirrored_count, 0);
    assert_eq!(cline_rep.failed_count, 0);
}

#[tokio::test]
async fn auto_mirror_antigravity_is_same_family_only_and_never_writes_stray_handoffs() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let project_dir = home.join("code").join("ag-mirror-app");
    fs::create_dir_all(&project_dir).unwrap();
    let ag_dir = home.join(".gemini").join("antigravity");
    fs::create_dir_all(ag_dir.join("conversations")).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-local-ag"), Some("Local AG Mac"))
        .await
        .expect("init_huma");

    // 1. Ingest a local Codex session (must NEVER be cross-agent mirrored into Antigravity)
    write_sample_codex_rollout(
        &home,
        &project_dir,
        "44444444-5555-4666-8777-888888888884",
        &[
            ("user", "Codex prompt", "2026-12-05T13:00:01.000Z"),
            ("assistant", "Codex reply", "2026-12-05T13:00:05.000Z"),
        ],
    );
    engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // 2. Seed a remote Antigravity head from another device WITHOUT a native `.db` mirror
    //    (remove the local_head_bindings row that ingest_exported_session writes so SQLite
    //    accurately represents a remote head pulled from another machine, not yet on local disk).
    {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::enterprise_default();
        let remote_conv = "55555555-6666-4777-8888-999999999995";
        huma_core::ingest::ingest_exported_session(
            &huma_core::ingest::IngestRequest {
                device_id: "remote-other-mac".to_string(),
                harness: huma_core::ids::HarnessId::Antigravity,
                conversation_id: Some(remote_conv.to_string()),
                title: "Remote AG Session Without Binary Mirror".to_string(),
                created_at: "2026-12-05T13:05:00Z".to_string(),
                updated_at: "2026-12-05T13:05:10Z".to_string(),
                turns: vec![huma_core::ingest::IngestTurn {
                    step_index: Some(0),
                    role: huma_core::model::TurnRole::User,
                    turn_type: huma_core::model::TurnType::Message,
                    content: "Hello from remote Antigravity".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: huma_core::model::TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-05T13:05:05Z".to_string(),
                    metadata: None,
                }],
                artifacts: Vec::new(),
                snapshot_kind: huma_core::model::SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();
        db.with_raw_connection(|conn| {
            conn.execute(
                "DELETE FROM local_head_bindings WHERE harness = 'antigravity' AND source_conversation_id = ?1",
                rusqlite::params![remote_conv],
            )?;
            Ok(())
        })
        .unwrap();
    }

    set_harness_auto_mirror(&paths, "antigravity", true).unwrap();
    let rep = engine
        .run_auto_mirror_pass(Some("antigravity"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("run antigravity mirror pass");

    assert_eq!(rep.mirrored_count, 0);
    assert_eq!(rep.failed_count, 0);
    assert_eq!(
        rep.skipped_count, 0,
        "RC4: remote mirrorless antigravity head is filtered out in SQL before LIMIT 25 (codex excluded)"
    );
    assert!(
        find_files_with_ext(&ag_dir, "md").is_empty(),
        "Antigravity auto-mirror must NEVER write stray .md handoff files"
    );
}

#[tokio::test]
async fn sync_service_triggers_auto_mirror_and_emits_callback_and_log() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let project_dir = home.join("code").join("sync-auto-mirror-app");
    fs::create_dir_all(&project_dir).unwrap();
    fs::create_dir_all(home.join(".claude").join("projects")).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(
        paths.clone(),
        AdapterEnv::with_home(&home),
    ));
    engine
        .init_huma(None, Some("dev-svc-mirror"), Some("Svc Mirror Mac"))
        .await
        .expect("init_huma");

    set_harness_auto_mirror(&paths, "claude-code", true).unwrap();
    write_sample_codex_rollout(
        &home,
        &project_dir,
        "66666666-7777-4888-8999-aaaaaaaaaaa6",
        &[
            ("user", "Sync service auto-mirror test", "2026-12-05T14:00:01.000Z"),
            ("assistant", "Confirmed mirrored by SyncService.", "2026-12-05T14:00:05.000Z"),
        ],
    );

    let svc = Arc::new(SyncService::new(paths.clone(), Arc::clone(&engine)));
    let mirror_reports = Arc::new(std::sync::Mutex::new(Vec::new()));
    let cb_reports = Arc::clone(&mirror_reports);
    svc.set_auto_mirror_callback(Arc::new(move |rep| {
        cb_reports.lock().unwrap().push(rep);
    }));

    let res = svc
        .sync_now(None, Some(false))
        .await
        .expect("sync_now with auto-mirror");
    assert!(res.completed);

    {
        let reps = mirror_reports.lock().unwrap();
        assert_eq!(reps.len(), 1, "auto-mirror callback must fire once");
        assert_eq!(reps[0].mirrored_count, 1);
        assert_eq!(reps[0].by_harness.get("claude-code").copied(), Some(1));
    }

    let log_text = fs::read_to_string(&paths.v2_sync_log_path).expect("read sync.log");
    assert!(
        log_text.contains("[auto-mirror] mirrored=1 skipped=0 failed=0"),
        "sync.log must record [auto-mirror] summary; got:\n{log_text}"
    );

    // Second sync_now must not re-mirror or create duplicates
    let res2 = svc
        .sync_now(None, Some(false))
        .await
        .expect("second sync_now");
    assert!(res2.completed);
    assert_eq!(mirror_reports.lock().unwrap().len(), 1);
    let (db, _, _) = engine.open_store().unwrap();
    assert_eq!(db.count_sessions(None).unwrap(), 1);
}

#[tokio::test]
async fn auto_mirror_probe_failure_refuses_overwrite_and_recreates_on_not_found() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let project_dir = home.join("code").join("probe-safety-app");
    fs::create_dir_all(&project_dir).unwrap();
    fs::create_dir_all(home.join(".claude").join("projects")).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-probe-safety"), Some("Probe Safety Mac"))
        .await
        .expect("init_huma");

    let codex_uuid = "77777777-8888-4999-8aaa-bbbbbbbbbbb7";
    write_sample_codex_rollout(
        &home,
        &project_dir,
        codex_uuid,
        &[
            ("user", "Original prompt", "2026-12-05T15:00:01.000Z"),
            ("assistant", "Original reply", "2026-12-05T15:00:05.000Z"),
        ],
    );
    engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .unwrap();

    set_harness_auto_mirror(&paths, "claude-code", true).unwrap();
    let rep1 = engine
        .run_auto_mirror_pass(Some("claude-code"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .unwrap();
    assert_eq!(rep1.mirrored_count, 1);

    let cc_files = find_files_with_ext(&home.join(".claude").join("projects"), "jsonl");
    assert_eq!(cc_files.len(), 1);
    let cc_file = cc_files[0].clone();
    let original_bytes = fs::read(&cc_file).expect("read mirrored cc jsonl");

    // Advance source Codex head so `list_unmirrored_heads_for_target` queues an update
    write_sample_codex_rollout(
        &home,
        &project_dir,
        codex_uuid,
        &[
            ("user", "Original prompt", "2026-12-05T15:00:01.000Z"),
            ("assistant", "Original reply", "2026-12-05T15:00:05.000Z"),
            (
                "user",
                "Source turn 3 that MUST NOT clobber on probe error",
                "2026-12-05T15:02:00.000Z",
            ),
        ],
    );
    engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            harness: Some("codex".to_string()),
            force: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // 1. Transient SQLite lock / I/O error during overwrite-safety probe MUST fail safely
    //    and NEVER fall through to `force: true` overwrite!
    engine.set_auto_mirror_probe_hook(Some(Arc::new(|_hid, _cid| {
        Err(huma_adapters::AdapterError::Sqlite(
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                Some("database is locked".to_string()),
            ),
        ))
    })));
    let err_rep = engine
        .run_auto_mirror_pass(Some("claude-code"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .unwrap();
    assert_eq!(err_rep.mirrored_count, 0);
    assert_eq!(err_rep.failed_count, 1);
    assert_eq!(
        fs::read(&cc_file).unwrap(),
        original_bytes,
        "local mirrored file must remain 100% untouched when probe returns Sqlite error"
    );

    // 2. Panic during overwrite-safety probe MUST ALSO fail safely and NEVER overwrite!
    engine.set_auto_mirror_probe_hook(Some(Arc::new(|_hid, _cid| {
        panic!("simulated transient probe panic");
    })));
    let panic_rep = engine
        .run_auto_mirror_pass(Some("claude-code"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .unwrap();
    assert_eq!(panic_rep.mirrored_count, 0);
    assert_eq!(panic_rep.failed_count, 1);
    assert_eq!(
        fs::read(&cc_file).unwrap(),
        original_bytes,
        "local mirrored file must remain 100% untouched when probe panics"
    );

    let log_text = fs::read_to_string(&paths.v2_sync_log_path).expect("read sync.log");
    assert!(log_text.contains("overwrite safety probe failed (refusing overwrite)"));
    assert!(log_text.contains("overwrite safety probe panicked (refusing overwrite)"));

    // 3. Deleting the local mirrored file causes `ConversationNotFound`, which safely
    //    recreates the file with `force: false`!
    engine.set_auto_mirror_probe_hook(None);
    fs::remove_file(&cc_file).expect("remove local mirrored file");
    assert!(!cc_file.exists());

    let recreate_rep = engine
        .run_auto_mirror_pass(Some("claude-code"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .unwrap();
    assert_eq!(recreate_rep.mirrored_count, 1);
    assert_eq!(recreate_rep.failed_count, 0);
    let recreated_text = fs::read_to_string(&cc_file).expect("read recreated cc jsonl");
    assert!(recreated_text.contains("Source turn 3 that MUST NOT clobber on probe error"));
}

#[tokio::test]
async fn auto_mirror_binary_zero_turn_mtime_guard_skips_locally_modified_pb() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let ag_dir = home.join(".gemini").join("antigravity");
    let conv_dir = ag_dir.join("conversations");
    fs::create_dir_all(&conv_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-local-pb"), Some("Local PB Mac"))
        .await
        .expect("init_huma");

    let conv_id = "88888888-9999-4aaa-8bbb-ccccccccccc8";
    let (db, cas, clock) = engine.open_store().unwrap();
    let dlp = huma_core::dlp::DefaultDlpScanner::new();
    let policy = huma_core::traits::DlpPolicy::enterprise_default();

    // Seed remote encrypted `.pb`-only Antigravity head (0 plaintext turns, valid native .pb mirror)
    let seed_pb_head = |pb_bytes: &[u8], updated_at: &str| {
        let outcome = huma_core::ingest::ingest_exported_session(
            &huma_core::ingest::IngestRequest {
                device_id: "remote-pb-mac".to_string(),
                harness: huma_core::ids::HarnessId::Antigravity,
                conversation_id: Some(conv_id.to_string()),
                title: "Remote Encrypted PB Session".to_string(),
                created_at: "2026-12-05T16:00:00Z".to_string(),
                updated_at: updated_at.to_string(),
                turns: Vec::new(),
                artifacts: vec![huma_core::ingest::IngestArtifact {
                    relative_path: ".huma-native/antigravity/conversation.pb".to_string(),
                    artifact_kind: huma_core::model::ArtifactKind::NativeMirror,
                    bytes: pb_bytes.to_vec(),
                    mime_type: Some("application/octet-stream".to_string()),
                }],
                snapshot_kind: huma_core::model::SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();
        outcome
    };

    let outcome1 = seed_pb_head(b"initial-encrypted-pb-payload-v1", "2026-12-05T16:00:10Z");
    // Remove local binding written by ingest_exported_session so it looks like a pulled remote head
    db.with_raw_connection(|conn| {
        conn.execute(
            "DELETE FROM local_head_bindings WHERE harness = 'antigravity' AND source_conversation_id = ?1",
            rusqlite::params![conv_id],
        )?;
        Ok(())
    })
    .unwrap();

    set_harness_auto_mirror(&paths, "antigravity", true).unwrap();
    let rep1 = engine
        .run_auto_mirror_pass(Some("antigravity"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .unwrap();
    assert_eq!(rep1.mirrored_count, 1);
    assert_eq!(rep1.failed_count, 0);

    let local_pb = conv_dir.join(format!("{conv_id}.pb"));
    assert_eq!(fs::read(&local_pb).unwrap(), b"initial-encrypted-pb-payload-v1");

    // Simulate user modifying the encrypted `.pb` file locally (plaintext turn count stays 0,
    // but file mtime advances past `AutoMirrorRecord.target_file_mtime_ms`).
    std::thread::sleep(Duration::from_millis(25));
    fs::write(&local_pb, b"locally-edited-encrypted-pb-bytes").unwrap();
    // Ensure stored watermark is strictly older even on coarse-mtime filesystems
    let mut rec = db
        .get_auto_mirror_record_for_session_head(
            "antigravity",
            &outcome1.session_id.to_string(),
            outcome1.head_id.as_str(),
        )
        .unwrap()
        .expect("stored auto mirror record");
    assert_eq!(rec.target_turn_count, 0);
    rec.target_file_mtime_ms = Some(rec.target_file_mtime_ms.unwrap_or(1_700_000_000_000) - 5_000);
    db.upsert_auto_mirror_record(&rec).unwrap();

    // Advance remote `.pb` head on `remote-pb-mac` (rebind back to remote head as if pulled)
    let _outcome2 = seed_pb_head(b"remote-updated-pb-payload-v2", "2026-12-05T16:05:10Z");

    let rep2 = engine
        .run_auto_mirror_pass(Some("antigravity"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .unwrap();
    assert_eq!(rep2.mirrored_count, 0);
    assert_eq!(rep2.skipped_count, 1);
    assert_eq!(rep2.failed_count, 0);
    assert_eq!(
        fs::read(&local_pb).unwrap(),
        b"locally-edited-encrypted-pb-bytes",
        "locally modified zero-turn encrypted .pb file must NOT be overwritten"
    );
}

#[tokio::test]
async fn auto_mirror_rc1_per_harness_lock_non_blocking_fast_text_first_and_incremental_progress() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let project_dir = home.join("code").join("rc1-order-app");
    fs::create_dir_all(&project_dir).unwrap();
    fs::create_dir_all(home.join(".claude").join("projects")).unwrap();
    fs::create_dir_all(home.join(".codex").join("sessions")).unwrap();
    fs::create_dir_all(home.join(".gemini").join("antigravity").join("conversations")).unwrap();
    // Deliberately do NOT create `~/.gemini/antigravity-cli` so `agy-cli` remains undetected!

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(
        paths.clone(),
        AdapterEnv::with_home(&home),
    ));
    engine
        .init_huma(None, Some("dev-rc1-local"), Some("RC1 Local Mac"))
        .await
        .expect("init_huma");

    // Seed 1 local Codex session (eligible for claude-code)
    write_sample_codex_rollout(
        &home,
        &project_dir,
        "11111111-1111-4111-8111-111111111101",
        &[
            ("user", "RC1 fast text session", "2026-12-05T17:00:01.000Z"),
            ("assistant", "Mirrored before binary harnesses.", "2026-12-05T17:00:05.000Z"),
        ],
    );
    engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // Seed 2 remote Antigravity binary-mirror heads
    {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();
        for idx in 1..=2usize {
            let cid = format!("22222222-2222-4222-8222-22222222220{idx}");
            huma_core::ingest::ingest_exported_session(
                &huma_core::ingest::IngestRequest {
                    device_id: "remote-rc1-mac".to_string(),
                    harness: huma_core::ids::HarnessId::Antigravity,
                    conversation_id: Some(cid.clone()),
                    title: format!("Remote AG Session #{idx}"),
                    created_at: format!("2026-12-05T17:0{idx}:00Z"),
                    updated_at: format!("2026-12-05T17:0{idx}:10Z"),
                    turns: Vec::new(),
                    artifacts: vec![huma_core::ingest::IngestArtifact {
                        relative_path: ".huma-native/antigravity/conversation.pb".to_string(),
                        artifact_kind: huma_core::model::ArtifactKind::NativeMirror,
                        bytes: format!("rc1-pb-payload-{idx}").into_bytes(),
                        mime_type: Some("application/octet-stream".to_string()),
                    }],
                    snapshot_kind: huma_core::model::SnapshotKind::HeadLatest,
                    ..Default::default()
                },
                &db,
                cas.as_ref(),
                &clock,
                &dlp,
                &policy,
            )
            .unwrap();
            db.with_raw_connection(|conn| {
                conn.execute(
                    "DELETE FROM local_head_bindings WHERE harness = 'antigravity' AND source_conversation_id = ?1",
                    rusqlite::params![cid],
                )?;
                Ok(())
            })
            .unwrap();
        }
    }

    // Enable autoMirror on fast text harnesses + antigravity + UNDETECTED agy-cli
    set_harness_auto_mirror(&paths, "antigravity", true).unwrap();
    set_harness_auto_mirror(&paths, "agy-cli", true).unwrap();
    set_harness_auto_mirror(&paths, "claude-code", true).unwrap();
    set_harness_auto_mirror(&paths, "codex", true).unwrap();

    // 1. Fast-text-first ordering + undetected skip + live incremental progress + incremental sync.log
    let visited = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let visited_cb = Arc::clone(&visited);
    engine.set_auto_mirror_harness_hook(Some(Arc::new(move |slug: &str| {
        visited_cb.lock().unwrap().push(slug.to_string());
    })));

    let progress_events =
        Arc::new(std::sync::Mutex::new(Vec::<AutoMirrorProgressEvent>::new()));
    let progress_cb_ref = Arc::clone(&progress_events);
    let progress_cb: crate::engine::AutoMirrorProgressCallback =
        Arc::new(move |ev: AutoMirrorProgressEvent| {
            progress_cb_ref.lock().unwrap().push(ev);
        });

    let rep = engine
        .run_auto_mirror_pass_with_progress(None, DEFAULT_AUTO_MIRROR_PER_CYCLE, Some(progress_cb))
        .await
        .expect("run multi-harness auto mirror pass");
    engine.set_auto_mirror_harness_hook(None);

    assert_eq!(rep.mirrored_count, 3);
    assert_eq!(rep.by_harness.get("claude-code").copied(), Some(1));
    assert_eq!(rep.by_harness.get("antigravity").copied(), Some(2));
    assert!(
        !rep.by_harness.contains_key("agy-cli"),
        "undetected agy-cli must be skipped even when autoMirror == true in config.json"
    );

    let order = visited.lock().unwrap().clone();
    assert!(
        !order.iter().any(|h| h == "agy-cli"),
        "undetected agy-cli must never enter auto-mirror pass; order={order:?}"
    );
    let cc_idx = order.iter().position(|h| h == "claude-code").expect("claude-code ran");
    let codex_idx = order.iter().position(|h| h == "codex").expect("codex ran");
    let ag_idx = order.iter().position(|h| h == "antigravity").expect("antigravity ran");
    assert!(
        cc_idx < ag_idx && codex_idx < ag_idx,
        "fast text harnesses must run strictly before binary-mirror antigravity; order={order:?}"
    );

    let events = progress_events.lock().unwrap().clone();
    assert_eq!(
        events,
        vec![
            AutoMirrorProgressEvent {
                harness: "claude-code".to_string(),
                completed: 0,
                total: 1,
                mirrored: 0,
                active: true,
            },
            AutoMirrorProgressEvent {
                harness: "claude-code".to_string(),
                completed: 1,
                total: 1,
                mirrored: 1,
                active: true,
            },
            AutoMirrorProgressEvent {
                harness: "claude-code".to_string(),
                completed: 1,
                total: 1,
                mirrored: 1,
                active: false,
            },
            AutoMirrorProgressEvent {
                harness: "antigravity".to_string(),
                completed: 0,
                total: 2,
                mirrored: 0,
                active: true,
            },
            AutoMirrorProgressEvent {
                harness: "antigravity".to_string(),
                completed: 1,
                total: 2,
                mirrored: 1,
                active: true,
            },
            AutoMirrorProgressEvent {
                harness: "antigravity".to_string(),
                completed: 2,
                total: 2,
                mirrored: 2,
                active: true,
            },
            AutoMirrorProgressEvent {
                harness: "antigravity".to_string(),
                completed: 2,
                total: 2,
                mirrored: 2,
                active: false,
            },
        ],
        "on_progress must emit start (active=true), per-candidate updates, and finish (active=false)"
    );

    let log_text = fs::read_to_string(&paths.v2_sync_log_path).expect("read sync.log");
    assert!(log_text.contains("[auto-mirror] mirrored harness=antigravity"));
    assert!(log_text.contains("(1/2)"));
    assert!(log_text.contains("(2/2)"));

    // 2. Per-harness lock isolation: holding `antigravity`'s lock MUST NOT block `claude-code`!
    write_sample_codex_rollout(
        &home,
        &project_dir,
        "11111111-1111-4111-8111-111111111102",
        &[
            ("user", "Concurrent fast mirror while AG is locked", "2026-12-05T17:10:01.000Z"),
            ("assistant", "Must finish immediately.", "2026-12-05T17:10:05.000Z"),
        ],
    );
    engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .unwrap();

    let ag_guard = engine.lock_auto_mirror_harness_for_test("antigravity").await;

    let cc_rep = tokio::time::timeout(
        Duration::from_secs(2),
        engine.run_auto_mirror_pass(Some("claude-code"), DEFAULT_AUTO_MIRROR_PER_CYCLE),
    )
    .await
    .expect("claude-code must NOT block while antigravity lock is held")
    .expect("claude-code pass ok");
    assert_eq!(cc_rep.mirrored_count, 1);

    // Meanwhile, a second `antigravity` pass DOES respect same-harness serialization until released
    let eng_for_ag = Arc::clone(&engine);
    let ag_waiter = tokio::spawn(async move {
        eng_for_ag
            .run_auto_mirror_pass(Some("antigravity"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
            .await
    });
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        !ag_waiter.is_finished(),
        "same-harness antigravity pass must wait while antigravity lock is held"
    );
    drop(ag_guard);
    let ag_res = tokio::time::timeout(Duration::from_secs(2), ag_waiter)
        .await
        .expect("antigravity pass finishes once lock drops")
        .expect("join ok")
        .expect("antigravity pass ok");
    assert_eq!(ag_res.failed_count, 0);
}

#[tokio::test]
async fn auto_mirror_rc2_antigravity_reconciler_and_ls_exit_watcher_restore_wiped_proto() {
    use huma_adapters::tier1::antigravity::proto_wire::list_summaries_state_conversation_ids;
    use std::sync::atomic::{AtomicBool, Ordering};

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let project_dir = home.join("code").join("rc2-reconcile-app");
    fs::create_dir_all(&project_dir).unwrap();
    let ag_dir = home.join(".gemini").join("antigravity");
    let conv_dir = ag_dir.join("conversations");
    fs::create_dir_all(&conv_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(
        paths.clone(),
        AdapterEnv::with_home(&home),
    ));
    engine
        .init_huma(None, Some("dev-rc2-local"), Some("RC2 Local Mac"))
        .await
        .expect("init_huma");

    let conv_id = "33333333-3333-4333-8333-333333333301";
    {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();
        huma_core::ingest::ingest_exported_session(
            &huma_core::ingest::IngestRequest {
                device_id: "remote-rc2-mac".to_string(),
                harness: huma_core::ids::HarnessId::Antigravity,
                conversation_id: Some(conv_id.to_string()),
                title: "RC2 Wiped Proto Recovery Session".to_string(),
                created_at: "2026-12-05T18:00:00Z".to_string(),
                updated_at: "2026-12-05T18:00:10Z".to_string(),
                turns: Vec::new(),
                artifacts: vec![huma_core::ingest::IngestArtifact {
                    relative_path: ".huma-native/antigravity/conversation.pb".to_string(),
                    artifact_kind: huma_core::model::ArtifactKind::NativeMirror,
                    bytes: b"rc2-encrypted-pb-payload".to_vec(),
                    mime_type: Some("application/octet-stream".to_string()),
                }],
                snapshot_kind: huma_core::model::SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();
        db.with_raw_connection(|conn| {
            conn.execute(
                "DELETE FROM local_head_bindings WHERE harness = 'antigravity' AND source_conversation_id = ?1",
                rusqlite::params![conv_id],
            )?;
            Ok(())
        })
        .unwrap();
    }

    // Simulate Antigravity Desktop `language_server` currently RUNNING while mirroring
    let ls_running = Arc::new(AtomicBool::new(true));
    let ls_polls_after_start = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ls_hook_flag = Arc::clone(&ls_running);
    let ls_hook_polls = Arc::clone(&ls_polls_after_start);
    engine.set_antigravity_ls_running_hook(Some(Arc::new(move || {
        ls_hook_polls.fetch_add(1, Ordering::SeqCst);
        ls_hook_flag.load(Ordering::SeqCst)
    })));

    set_harness_auto_mirror(&paths, "antigravity", true).unwrap();
    let rep = engine
        .run_auto_mirror_pass(Some("antigravity"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("mirror antigravity while LS running");
    assert_eq!(rep.mirrored_count, 1);
    assert!(
        engine.is_antigravity_proto_reconcile_pending(),
        "mirroring while LS is running must arm pending proto reconciliation"
    );

    // Simulate `language_server` flushing RAM on idle/quit and wiping `conv_id` from agyhub_summaries_proto.pb!
    let proto_path = ag_dir.join("agyhub_summaries_proto.pb");
    fs::write(&proto_path, b"").expect("simulate LS proto wipe");
    assert!(
        list_summaries_state_conversation_ids(&fs::read(&proto_path).unwrap())
            .unwrap()
            .is_empty()
    );

    // Start SyncService with a fast 25ms LS-exit watcher interval for deterministic testing
    ls_polls_after_start.store(0, Ordering::SeqCst);
    let svc = Arc::new(
        SyncService::new(paths.clone(), Arc::clone(&engine))
            .with_ag_ls_watch_interval(Duration::from_millis(25)),
    );
    svc.start(Some(3600.0), Some(3600.0), None, Some(false))
        .await
        .expect("start sync service");

    // Wait until run_loop has finished startup watcher setup and polled LS as `running == true`
    // at least twice (startup reconcile + >=1 25ms watcher tick).
    for _ in 0..80 {
        if ls_polls_after_start.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        ls_polls_after_start.load(Ordering::SeqCst) >= 2,
        "LS-exit watcher must have polled language_server status while running"
    );

    // While LS is still running, proto must NOT be rewritten (`skip_if_ls_running = true`)
    assert!(
        list_summaries_state_conversation_ids(&fs::read(&proto_path).unwrap())
            .unwrap()
            .is_empty(),
        "watcher must not rewrite agyhub_summaries_proto.pb while LS is still running"
    );

    // User quits Antigravity (Cmd+Q): `language_server` exits (`true -> false`)!
    ls_running.store(false, Ordering::SeqCst);

    let mut restored = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if let Ok(bytes) = fs::read(&proto_path) {
            if let Ok(ids) = list_summaries_state_conversation_ids(&bytes) {
                if ids.iter().any(|id| id == conv_id) {
                    restored = true;
                    break;
                }
            }
        }
    }

    svc.stop(false).await.expect("stop sync service");
    assert!(
        restored,
        "LS-exit watcher MUST restore wiped conversation into agyhub_summaries_proto.pb immediately after LS exits"
    );
    assert!(!engine.is_antigravity_proto_reconcile_pending());

    let log_text = fs::read_to_string(&paths.v2_sync_log_path).expect("read sync.log");
    assert!(log_text.contains("[auto-mirror] detected Antigravity language_server exit"));
    assert!(log_text.contains("[auto-mirror] reconciled Antigravity summaries:"));
    assert!(log_text.contains("cli_clobbers_healed="));
}

#[tokio::test]
async fn ingest_rc3_daemon_captures_antigravity_native_mirror_and_backfills_missing_heads() {
    use huma_adapters::tier1::antigravity::native_mirror::{
        upsert_conversation_summary_row, UpsertConversationSummaryRowInput,
    };

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let ag_dir = home.join(".gemini").join("antigravity");
    let conv_dir = ag_dir.join("conversations");
    fs::create_dir_all(&conv_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-rc3-local"), Some("RC3 Local Mac"))
        .await
        .expect("init_huma");

    let summary_db = ag_dir.join("conversation_summaries.db");

    // 1. New local Antigravity conversation ingested on an automatic daemon tick
    //    (`include_native_mirror: false`, `snapshot_kind: Auto`) MUST still capture `.pb` mirror!
    let conv_daemon = "44444444-4444-4444-8444-444444444401";
    fs::write(
        conv_dir.join(format!("{conv_daemon}.pb")),
        b"daemon-captured-antigravity-pb-mirror",
    )
    .unwrap();
    upsert_conversation_summary_row(
        &summary_db,
        &UpsertConversationSummaryRowInput {
            conversation_id: conv_daemon,
            title: "Daemon Tick AG Session",
            preview: "daemon preview",
            step_count: 2,
            last_modified_time: "2026-12-05T19:00:00Z",
            last_user_input_time: Some("2026-12-05T19:00:00Z"),
            last_user_input_step_index: Some(1),
            workspace_uris: "[]",
            status: "CASCADE_RUN_STATUS_IDLE",
            source: "",
            project_id: "outside-of-project",
            agent_name: "",
            parent_conversation_id: "",
            nesting_depth: 0,
            app_data_dir: "antigravity",
            raw_summary: b"",
            group_id: "",
        },
    )
    .unwrap();

    let batch1 = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            include_native_mirror: false,
            snapshot_kind: Some(huma_core::model::SnapshotKind::Auto),
            force: false,
            ..Default::default()
        })
        .await
        .expect("daemon ingest");
    assert_eq!(batch1.created, 1);

    let (db, cas, clock) = engine.open_store().unwrap();
    let binding1 = db
        .find_binding(huma_core::ids::HarnessId::Antigravity, conv_daemon)
        .unwrap()
        .expect("binding for conv_daemon");
    let head1 = db
        .get_head(binding1.session_id, &binding1.head_id)
        .unwrap()
        .expect("head for conv_daemon");
    assert!(
        head1.has_native_mirror,
        "RC3: daemon tick (include_native_mirror: false) MUST capture native binary mirror for antigravity"
    );
    assert!(head1.native_mirror_hydrated);

    // 2. Backfill: existing local Antigravity session previously ingested WITHOUT native mirror
    //    (`has_native_mirror = false`, `native_mirror_redacted = false`, future mtime watermark
    //    that would normally trigger mtime fast-skip!) MUST be re-ingested once and gain its mirror!
    let conv_backfill = "44444444-4444-4444-8444-444444444402";
    fs::write(
        conv_dir.join(format!("{conv_backfill}.pb")),
        b"backfilled-antigravity-pb-mirror",
    )
    .unwrap();
    upsert_conversation_summary_row(
        &summary_db,
        &UpsertConversationSummaryRowInput {
            conversation_id: conv_backfill,
            title: "Pre-existing Mirrorless Local AG Session",
            preview: "backfill preview",
            step_count: 1,
            last_modified_time: "2026-12-05T18:30:00Z",
            last_user_input_time: Some("2026-12-05T18:30:00Z"),
            last_user_input_step_index: Some(0),
            workspace_uris: "[]",
            status: "CASCADE_RUN_STATUS_IDLE",
            source: "",
            project_id: "outside-of-project",
            agent_name: "",
            parent_conversation_id: "",
            nesting_depth: 0,
            app_data_dir: "antigravity",
            raw_summary: b"",
            group_id: "",
        },
    )
    .unwrap();

    let dlp = huma_core::dlp::DefaultDlpScanner::new();
    let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();
    let prior_outcome = huma_core::ingest::ingest_exported_session(
        &huma_core::ingest::IngestRequest {
            device_id: "dev-rc3-local".to_string(),
            harness: huma_core::ids::HarnessId::Antigravity,
            conversation_id: Some(conv_backfill.to_string()),
            title: "Pre-existing Mirrorless Local AG Session".to_string(),
            created_at: "2026-12-05T18:30:00Z".to_string(),
            updated_at: "2026-12-05T18:30:10Z".to_string(),
            source_mtime_ms: Some(i64::MAX / 2),
            turns: Vec::new(),
            artifacts: Vec::new(),
            snapshot_kind: huma_core::model::SnapshotKind::Auto,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        &dlp,
        &policy,
    )
    .unwrap();

    // Verify pre-backfill state: has_native_mirror == false, binding has high mtime & turn count
    let head_before = db
        .get_head(prior_outcome.session_id, &prior_outcome.head_id)
        .unwrap()
        .unwrap();
    assert!(!head_before.has_native_mirror);
    assert!(!head_before.native_mirror_redacted);
    db.upsert_binding(&huma_core::model::LocalHeadBinding {
        harness: huma_core::ids::HarnessId::Antigravity,
        source_conversation_id: conv_backfill.to_string(),
        session_id: prior_outcome.session_id,
        head_id: prior_outcome.head_id.clone(),
        bound_project_id: prior_outcome.project_id.clone(),
        last_ingested_mtime_ms: Some(i64::MAX / 2),
        last_ingested_turn_cnt: 999,
        bound_at: "2026-12-05T18:30:10Z".to_string(),
    })
    .unwrap();

    let batch2 = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            include_native_mirror: false,
            snapshot_kind: Some(huma_core::model::SnapshotKind::Auto),
            force: false,
            ..Default::default()
        })
        .await
        .expect("backfill daemon ingest");
    assert_eq!(
        batch2.updated, 1,
        "RC3: existing local mirrorless antigravity head must NOT be fast-skipped; must backfill once"
    );
    assert!(batch2.total_artifacts_written >= 1);

    let head_after = db
        .get_head(prior_outcome.session_id, &prior_outcome.head_id)
        .unwrap()
        .unwrap();
    assert!(
        head_after.has_native_mirror,
        "RC3: backfilled head must now have has_native_mirror == true"
    );
    assert!(head_after.native_mirror_hydrated);

    // Subsequent daemon tick is a clean no-op (backfill is strictly one-time)
    let batch3 = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            include_native_mirror: false,
            snapshot_kind: Some(huma_core::model::SnapshotKind::Auto),
            force: false,
            ..Default::default()
        })
        .await
        .expect("noop post-backfill ingest");
    assert_eq!(batch3.created, 0);
    assert_eq!(batch3.updated, 0);
}

#[tokio::test]
async fn auto_mirror_rc4_sql_filter_eliminates_top25_starvation_for_binary_harnesses() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let ag_dir = home.join(".gemini").join("antigravity");
    let conv_dir = ag_dir.join("conversations");
    fs::create_dir_all(&conv_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-rc4-local"), Some("RC4 Local Mac"))
        .await
        .expect("init_huma");

    let (db, cas, clock) = engine.open_store().unwrap();
    let dlp = huma_core::dlp::DefaultDlpScanner::new();
    let enterprise_policy = huma_core::traits::DlpPolicy::enterprise_default();
    let personal_policy = huma_core::traits::DlpPolicy::personal_e2ee_default();
    let fake_secret = ["ghp", "_0123456789abcdefghijklmnopqrstuvwxyzABCD"].concat();

    // Seed 5 OLDER eligible heads (timestamps 10:01..=10:05) with valid `.pb` native mirrors
    let mut eligible_ids = Vec::new();
    for idx in 1..=5usize {
        let cid = format!("55555555-5555-4555-8555-55555555550{idx}");
        eligible_ids.push(cid.clone());
        huma_core::ingest::ingest_exported_session(
            &huma_core::ingest::IngestRequest {
                device_id: "remote-starve-mac".to_string(),
                harness: huma_core::ids::HarnessId::Antigravity,
                conversation_id: Some(cid.clone()),
                title: format!("Older Eligible Binary Head #{idx}"),
                created_at: format!("2026-12-05T10:0{idx}:00Z"),
                updated_at: format!("2026-12-05T10:0{idx}:10Z"),
                turns: Vec::new(),
                artifacts: vec![huma_core::ingest::IngestArtifact {
                    relative_path: ".huma-native/antigravity/conversation.pb".to_string(),
                    artifact_kind: huma_core::model::ArtifactKind::NativeMirror,
                    bytes: format!("eligible-binary-payload-{idx}").into_bytes(),
                    mime_type: Some("application/octet-stream".to_string()),
                }],
                snapshot_kind: huma_core::model::SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &personal_policy,
        )
        .unwrap();
    }

    // Seed 25 NEWER unmirrorable heads (timestamps 10:06..=10:30):
    // 20 with has_native_mirror = 0, and 5 with native_mirror_redacted = 1 (stripped by enterprise DLP)
    for idx in 6..=30usize {
        let cid = format!("55555555-5555-4555-8555-5555555555{idx:02}");
        let is_redacted = idx > 25;
        let artifacts = if is_redacted {
            vec![huma_core::ingest::IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.pb".to_string(),
                artifact_kind: huma_core::model::ArtifactKind::NativeMirror,
                bytes: format!("binary-with-secret-{fake_secret}").into_bytes(),
                mime_type: Some("application/octet-stream".to_string()),
            }]
        } else {
            Vec::new()
        };
        let policy = if is_redacted {
            &enterprise_policy
        } else {
            &personal_policy
        };
        huma_core::ingest::ingest_exported_session(
            &huma_core::ingest::IngestRequest {
                device_id: "remote-starve-mac".to_string(),
                harness: huma_core::ids::HarnessId::Antigravity,
                conversation_id: Some(cid),
                title: format!("Newer Unmirrorable Head #{idx}"),
                created_at: format!("2026-12-05T10:{idx:02}:00Z"),
                updated_at: format!("2026-12-05T10:{idx:02}:10Z"),
                turns: vec![huma_core::ingest::IngestTurn {
                    step_index: Some(0),
                    role: huma_core::model::TurnRole::User,
                    turn_type: huma_core::model::TurnType::Message,
                    content: format!("Unmirrorable turn #{idx}"),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: huma_core::model::TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: format!("2026-12-05T10:{idx:02}:05Z"),
                    metadata: None,
                }],
                artifacts,
                snapshot_kind: huma_core::model::SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            policy,
        )
        .unwrap();
    }

    // Clear all local bindings so all 30 heads represent pulled remote heads
    db.with_raw_connection(|conn| {
        conn.execute(
            "DELETE FROM local_head_bindings WHERE harness = 'antigravity'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    set_harness_auto_mirror(&paths, "antigravity", true).unwrap();
    let rep = engine
        .run_auto_mirror_pass(Some("antigravity"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("run antigravity mirror pass");

    assert_eq!(
        rep.mirrored_count, 5,
        "RC4: all 5 older eligible binary heads must be mirrored without being starved by top-25 unmirrorable heads"
    );
    assert_eq!(rep.failed_count, 0);
    assert_eq!(rep.skipped_count, 0);

    for (i, cid) in eligible_ids.iter().enumerate() {
        let idx = i + 1;
        let pb_path = conv_dir.join(format!("{cid}.pb"));
        assert_eq!(
            fs::read(&pb_path).expect("mirrored .pb exists"),
            format!("eligible-binary-payload-{idx}").into_bytes()
        );
    }
}

#[tokio::test]
async fn resolve_dlp_policy_rc5_defaults_to_personal_allow_with_warning_and_honors_overrides() {
    use huma_core::traits::{DlpBinaryAction, DlpPolicy};

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-rc5-local"), Some("RC5 Local Mac"))
        .await
        .expect("init_huma");

    // 1. Default in personal serverless Mode A MUST be `personal_e2ee_default()` (AllowWithWarning)
    let default_policy = engine.resolve_dlp_policy();
    assert_eq!(default_policy, DlpPolicy::personal_e2ee_default());
    assert!(default_policy.enabled);
    assert!(!default_policy.block_on_text_match);
    assert_eq!(
        default_policy.binary_action,
        DlpBinaryAction::AllowWithWarning
    );

    // 2. Verify ingesting a binary mirror containing a secret preserves the mirror under default
    //    policy while STILL redacting the secret in canonical text turns!
    let fake_secret = ["ghp", "_0123456789abcdefghijklmnopqrstuvwxyzABCD"].concat();
    let (db, cas, clock) = engine.open_store().unwrap();
    let outcome = huma_core::ingest::ingest_exported_session(
        &huma_core::ingest::IngestRequest {
            device_id: "dev-rc5-local".to_string(),
            harness: huma_core::ids::HarnessId::Antigravity,
            conversation_id: Some("66666666-6666-4666-8666-666666666601".to_string()),
            title: "RC5 Binary Mirror + Secret Text".to_string(),
            created_at: "2026-12-05T20:00:00Z".to_string(),
            updated_at: "2026-12-05T20:00:10Z".to_string(),
            turns: vec![huma_core::ingest::IngestTurn {
                step_index: Some(0),
                role: huma_core::model::TurnRole::User,
                turn_type: huma_core::model::TurnType::Message,
                content: format!("Use token {fake_secret} for testing"),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: huma_core::model::TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: "2026-12-05T20:00:05Z".to_string(),
                metadata: None,
            }],
            artifacts: vec![huma_core::ingest::IngestArtifact {
                relative_path: ".huma-native/antigravity/conversation.pb".to_string(),
                artifact_kind: huma_core::model::ArtifactKind::NativeMirror,
                bytes: format!("opaque-pb-containing-{fake_secret}").into_bytes(),
                mime_type: Some("application/octet-stream".to_string()),
            }],
            snapshot_kind: huma_core::model::SnapshotKind::HeadLatest,
            ..Default::default()
        },
        &db,
        cas.as_ref(),
        &clock,
        engine.dlp_scanner().as_ref(),
        &default_policy,
    )
    .expect("ingest under default personal policy");

    assert!(outcome.dlp_findings_count >= 1);
    assert!(
        outcome.native_mirror_captured && !outcome.native_mirror_redacted,
        "RC5: personal default policy MUST preserve binary mirror with AllowWithWarning"
    );
    let head = db
        .get_head(outcome.session_id, &outcome.head_id)
        .unwrap()
        .unwrap();
    assert!(head.has_native_mirror);
    assert!(!head.native_mirror_redacted);
    let chain = db
        .get_head_turn_chain(outcome.session_id, &outcome.head_id)
        .unwrap();
    assert!(
        !chain[0].content.contains(&fake_secret),
        "RC5: text-level secret redaction MUST remain active"
    );

    // 3. Explicit user overrides in config.json (both shorthand and full DlpPolicy) are honored!
    let mut cfg = crate::config::read_json_object(&paths.config_path).unwrap();
    cfg.insert("dlpPolicy".to_string(), json!({ "binaryAction": "strip" }));
    write_json_atomic(&paths.config_path, &Value::Object(cfg.clone()), 0o644).unwrap();
    assert_eq!(
        engine.resolve_dlp_policy().binary_action,
        DlpBinaryAction::StripMirror
    );

    cfg.insert("dlpPolicy".to_string(), json!({ "binaryAction": "block" }));
    write_json_atomic(&paths.config_path, &Value::Object(cfg.clone()), 0o644).unwrap();
    assert_eq!(
        engine.resolve_dlp_policy().binary_action,
        DlpBinaryAction::BlockSession
    );

    cfg.insert(
        "dlpPolicy".to_string(),
        serde_json::to_value(DlpPolicy::enterprise_default()).unwrap(),
    );
    write_json_atomic(&paths.config_path, &Value::Object(cfg), 0o644).unwrap();
    assert_eq!(engine.resolve_dlp_policy(), DlpPolicy::enterprise_default());
}

#[tokio::test]
async fn v231_agy_cli_never_mirrors_desktop_antigravity_and_orders_after_antigravity() {
    assert_eq!(
        compatible_same_harnesses("antigravity"),
        &["antigravity", "agy-cli"]
    );
    assert_eq!(compatible_same_harnesses("agy-cli"), &["agy-cli"]);

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let ag_conv_dir = home.join(".gemini").join("antigravity").join("conversations");
    let cli_conv_dir = home
        .join(".gemini")
        .join("antigravity-cli")
        .join("conversations");
    fs::create_dir_all(&ag_conv_dir).unwrap();
    fs::create_dir_all(&cli_conv_dir).unwrap();
    fs::create_dir_all(home.join(".claude").join("projects")).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-v231-order"), Some("V231 Order Mac"))
        .await
        .expect("init_huma");

    let cid_desktop = "a1111111-1111-4111-8111-111111111101";
    let cid_cli_shared = "a1111111-1111-4111-8111-111111111102";
    let cid_cli_disk_only = "a1111111-1111-4111-8111-111111111103";
    // Pre-existing Desktop .pb on disk with NO auto_mirror_records row
    fs::write(
        ag_conv_dir.join(format!("{cid_cli_disk_only}.pb")),
        b"preexisting-desktop-pb",
    )
    .unwrap();

    let seed_remote_binary = |harness: huma_core::ids::HarnessId, cid: &str, payload: &[u8], ts: &str| {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();
        let rel_path = if harness == huma_core::ids::HarnessId::AgyCli {
            ".huma-native/agy-cli/conversation.pb"
        } else {
            ".huma-native/antigravity/conversation.pb"
        };
        let turns = if harness == huma_core::ids::HarnessId::AgyCli {
            vec![huma_core::ingest::IngestTurn {
                step_index: Some(0),
                role: huma_core::model::TurnRole::User,
                turn_type: huma_core::model::TurnType::Message,
                content: format!("Real CLI user prompt for {cid}"),
                thinking: None,
                tool_calls: Vec::new(),
                model: None,
                status: huma_core::model::TurnStatus::Completed,
                usage: None,
                code_provenance: None,
                created_at: ts.to_string(),
                metadata: None,
            }]
        } else {
            Vec::new()
        };
        huma_core::ingest::ingest_exported_session(
            &huma_core::ingest::IngestRequest {
                device_id: "remote-v231-mac".to_string(),
                harness,
                conversation_id: Some(cid.to_string()),
                title: format!("Remote {} {cid}", harness.as_str()),
                created_at: ts.to_string(),
                updated_at: ts.to_string(),
                turns,
                artifacts: vec![huma_core::ingest::IngestArtifact {
                    relative_path: rel_path.to_string(),
                    artifact_kind: huma_core::model::ArtifactKind::NativeMirror,
                    bytes: payload.to_vec(),
                    mime_type: Some("application/octet-stream".to_string()),
                }],
                snapshot_kind: huma_core::model::SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();
        db.with_raw_connection(|conn| {
            conn.execute(
                "DELETE FROM local_head_bindings WHERE source_conversation_id = ?1",
                rusqlite::params![cid],
            )?;
            Ok(())
        })
        .unwrap();
    };

    seed_remote_binary(
        huma_core::ids::HarnessId::Antigravity,
        cid_desktop,
        b"desktop-pb-payload",
        "2026-12-05T10:01:00Z",
    );
    seed_remote_binary(
        huma_core::ids::HarnessId::AgyCli,
        cid_cli_shared,
        b"cli-shared-pb-payload",
        "2026-12-05T10:02:00Z",
    );
    seed_remote_binary(
        huma_core::ids::HarnessId::AgyCli,
        cid_cli_disk_only,
        b"cli-disk-only-payload",
        "2026-12-05T10:03:00Z",
    );

    // Enable autoMirror on agy-cli, antigravity, and fast text harness claude-code
    set_harness_auto_mirror(&paths, "agy-cli", true).unwrap();
    set_harness_auto_mirror(&paths, "antigravity", true).unwrap();
    set_harness_auto_mirror(&paths, "claude-code", true).unwrap();

    let visited = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let visited_cb = Arc::clone(&visited);
    engine.set_auto_mirror_harness_hook(Some(Arc::new(move |slug: &str| {
        visited_cb.lock().unwrap().push(slug.to_string());
    })));

    let rep = engine
        .run_auto_mirror_pass(None, DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("run auto-mirror pass");
    engine.set_auto_mirror_harness_hook(None);

    let order = visited.lock().unwrap().clone();
    assert_eq!(
        order,
        vec![
            "claude-code".to_string(),
            "antigravity".to_string(),
            "agy-cli".to_string()
        ],
        "fast text harnesses must run first, and antigravity MUST run strictly before agy-cli"
    );

    assert_eq!(rep.failed_count, 0);
    assert_eq!(rep.by_harness.get("antigravity").copied(), Some(2));
    assert_eq!(
        rep.by_harness.get("agy-cli").copied().unwrap_or(0),
        0,
        "agy-cli must NOT mirror Desktop antigravity sessions or CLI sessions already in Desktop antigravity"
    );
    assert!(ag_conv_dir.join(format!("{cid_desktop}.pb")).is_file());
    assert!(ag_conv_dir.join(format!("{cid_cli_shared}.pb")).is_file());
    assert!(!cli_conv_dir.join(format!("{cid_desktop}.pb")).exists());
    assert!(!cli_conv_dir.join(format!("{cid_cli_shared}.pb")).exists());
    assert!(!cli_conv_dir.join(format!("{cid_cli_disk_only}.pb")).exists());

    // When running `agy-cli` directly: a new remote Desktop `antigravity` session is still NEVER
    // mirrored into `agy-cli`, whereas an exclusive remote `agy-cli` session absent from Desktop IS.
    let cid_desktop_2 = "a1111111-1111-4111-8111-111111111104";
    let cid_cli_exclusive = "a1111111-1111-4111-8111-111111111105";
    seed_remote_binary(
        huma_core::ids::HarnessId::Antigravity,
        cid_desktop_2,
        b"desktop-2-pb-payload",
        "2026-12-05T10:04:00Z",
    );
    seed_remote_binary(
        huma_core::ids::HarnessId::AgyCli,
        cid_cli_exclusive,
        b"cli-exclusive-pb-payload",
        "2026-12-05T10:05:00Z",
    );

    let cli_rep = engine
        .run_auto_mirror_pass(Some("agy-cli"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("run agy-cli-only pass");
    assert_eq!(cli_rep.failed_count, 0);
    assert_eq!(cli_rep.mirrored_count, 1);
    assert_eq!(cli_rep.by_harness.get("agy-cli").copied(), Some(1));
    assert!(
        !cli_conv_dir.join(format!("{cid_desktop_2}.pb")).exists(),
        "agy-cli must NEVER mirror Desktop antigravity sessions"
    );
    assert_eq!(
        fs::read(cli_conv_dir.join(format!("{cid_cli_exclusive}.pb"))).unwrap(),
        b"cli-exclusive-pb-payload"
    );
}

#[tokio::test]
async fn v231_cross_agent_auto_mirror_requires_non_empty_user_turn() {
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{ToolCall, TurnRole, TurnStatus, TurnType};

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let project_dir = home.join("code").join("swarm-filter-app");
    fs::create_dir_all(&project_dir).unwrap();
    fs::create_dir_all(home.join(".claude").join("projects")).unwrap();
    fs::create_dir_all(home.join(".pi").join("agent").join("sessions")).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-v231-user-gate"), Some("V231 Gate Mac"))
        .await
        .expect("init_huma");

    let mk_turn = |step: u64, role: TurnRole, tt: TurnType, content: &str, tool_calls: Vec<ToolCall>| {
        IngestTurn {
            step_index: Some(step),
            role,
            turn_type: tt,
            content: content.to_string(),
            thinking: None,
            tool_calls,
            model: None,
            status: TurnStatus::Completed,
            usage: None,
            code_provenance: None,
            created_at: format!("2026-12-05T11:00:0{step}Z"),
            metadata: None,
        }
    };

    {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();

        let cases: Vec<(&str, &str, Vec<IngestTurn>)> = vec![
            (
                "b2222222-2222-4222-8222-222222222201",
                "Antigravity Session b2222222",
                vec![
                    mk_turn(
                        0,
                        TurnRole::System,
                        TurnType::SystemEvent,
                        "Swarm worker brief",
                        Vec::new(),
                    ),
                    mk_turn(
                        1,
                        TurnRole::Assistant,
                        TurnType::Message,
                        "I finished inspecting the logs and posted to the board.",
                        Vec::new(),
                    ),
                ],
            ),
            (
                "b2222222-2222-4222-8222-222222222202",
                "Antigravity Session b2222223",
                vec![
                    mk_turn(
                        0,
                        TurnRole::Assistant,
                        TurnType::ToolCall,
                        "",
                        vec![ToolCall {
                            id: Some("tc-1".to_string()),
                            name: "read_board".to_string(),
                            arguments: Some(json!({"since": 100})),
                            output: Some(json!({"messages": []})),
                            error: None,
                        }],
                    ),
                    mk_turn(
                        1,
                        TurnRole::Tool,
                        TurnType::ToolResult,
                        "{\"messages\":[]}",
                        Vec::new(),
                    ),
                ],
            ),
            (
                "b2222222-2222-4222-8222-222222222203",
                "Antigravity Session b2222224",
                vec![
                    mk_turn(0, TurnRole::User, TurnType::Message, "   \n\t  ", Vec::new()),
                    mk_turn(
                        1,
                        TurnRole::Assistant,
                        TurnType::Message,
                        "Whitespace prompt reply",
                        Vec::new(),
                    ),
                ],
            ),
            (
                "b2222222-2222-4222-8222-222222222204",
                "Antigravity Session b2222225",
                vec![
                    mk_turn(
                        0,
                        TurnRole::User,
                        TurnType::Message,
                        "\u{00A0}\u{3000}",
                        Vec::new(),
                    ),
                    mk_turn(
                        1,
                        TurnRole::Assistant,
                        TurnType::Message,
                        "Unicode whitespace prompt reply",
                        Vec::new(),
                    ),
                ],
            ),
            (
                "b2222222-2222-4222-8222-222222222205",
                "Implement streaming sync status",
                vec![
                    mk_turn(
                        0,
                        TurnRole::User,
                        TurnType::Message,
                        "Implement streaming sync status for the menubar popover",
                        Vec::new(),
                    ),
                    mk_turn(
                        1,
                        TurnRole::Assistant,
                        TurnType::Message,
                        "Added incremental progress callbacks.",
                        Vec::new(),
                    ),
                ],
            ),
        ];

        for (idx, (cid, title, turns)) in cases.into_iter().enumerate() {
            ingest_exported_session(
                &IngestRequest {
                    device_id: "remote-swarm-mac".to_string(),
                    harness: huma_core::ids::HarnessId::Antigravity,
                    conversation_id: Some(cid.to_string()),
                    title: title.to_string(),
                    created_at: format!("2026-12-05T11:0{idx}:00Z"),
                    updated_at: format!("2026-12-05T11:0{idx}:10Z"),
                    turns,
                    artifacts: Vec::new(),
                    snapshot_kind: huma_core::model::SnapshotKind::HeadLatest,
                    ..Default::default()
                },
                &db,
                cas.as_ref(),
                &clock,
                &dlp,
                &policy,
            )
            .unwrap();
        }
        db.with_raw_connection(|conn| {
            conn.execute(
                "DELETE FROM local_head_bindings WHERE harness = 'antigravity'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    }

    set_harness_auto_mirror(&paths, "claude-code", true).unwrap();
    set_harness_auto_mirror(&paths, "pi", true).unwrap();

    let rep = engine
        .run_auto_mirror_pass(None, DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("run cross-agent auto-mirror pass");

    assert_eq!(rep.failed_count, 0);
    assert_eq!(
        rep.by_harness.get("claude-code").copied(),
        Some(1),
        "only the real session with >=1 non-empty user turn may mirror into claude-code"
    );
    assert_eq!(
        rep.by_harness.get("pi").copied(),
        Some(1),
        "only the real session with >=1 non-empty user turn may mirror into pi"
    );
    assert_eq!(rep.mirrored_count, 2);
    // The 3 ASCII-empty/0-user-turn sessions are filtered out in SQL before LIMIT 25;
    // the 1 Unicode-whitespace (`\u{00A0}\u{3000}`) user-turn session is caught by the
    // Rust belt-and-suspenders guard in `mirror_single_candidate` (1 skip per target = 2).
    assert_eq!(rep.skipped_count, 2);

    let cc_files = find_files_with_ext(&home.join(".claude").join("projects"), "jsonl");
    assert_eq!(cc_files.len(), 1);
    assert!(fs::read_to_string(&cc_files[0])
        .unwrap()
        .contains("Implement streaming sync status for the menubar popover"));

    let pi_files = find_files_with_ext(&home.join(".pi").join("agent").join("sessions"), "jsonl");
    assert_eq!(pi_files.len(), 1);
    assert!(fs::read_to_string(&pi_files[0])
        .unwrap()
        .contains("Implement streaming sync status for the menubar popover"));
}

#[tokio::test]
async fn v231_echo_loop_guard_skips_internal_non_user_steps_and_forks_on_real_user_turn() {
    use huma_adapters::tier1::antigravity::native_mirror::{
        upsert_conversation_summary_row, UpsertConversationSummaryRowInput,
    };
    use huma_core::ingest::{ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn};
    use huma_core::model::{ArtifactKind, SnapshotKind, TurnRole, TurnStatus, TurnType};

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let ag_dir = home.join(".gemini").join("antigravity");
    let conv_dir = ag_dir.join("conversations");
    fs::create_dir_all(&conv_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-v231-echo"), Some("V231 Echo Mac"))
        .await
        .expect("init_huma");

    let conv_id = "c3333333-3333-4333-8333-333333333301";
    let initial_transcript = [
        json!({
            "step_index": 0,
            "type": "USER_INPUT",
            "created_at": "2026-12-05T12:00:01Z",
            "content": "Diagnose the mmp sidebar duplicates"
        })
        .to_string(),
        json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-05T12:00:05Z",
            "content": "Found two stale UUIDv5 duplicate snapshots."
        })
        .to_string(),
    ]
    .join("\n")
        + "\n";

    let (orig_sid, orig_hid) = {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();
        let out = ingest_exported_session(
            &IngestRequest {
                device_id: "remote-echo-mac".to_string(),
                harness: huma_core::ids::HarnessId::Antigravity,
                conversation_id: Some(conv_id.to_string()),
                title: "Diagnose mmp sidebar duplicates".to_string(),
                created_at: "2026-12-05T12:00:00Z".to_string(),
                updated_at: "2026-12-05T12:00:10Z".to_string(),
                turns: vec![
                    IngestTurn {
                        step_index: Some(0),
                        role: TurnRole::User,
                        turn_type: TurnType::Message,
                        content: "Diagnose the mmp sidebar duplicates".to_string(),
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: "2026-12-05T12:00:01Z".to_string(),
                        metadata: None,
                    },
                    IngestTurn {
                        step_index: Some(1),
                        role: TurnRole::Assistant,
                        turn_type: TurnType::Message,
                        content: "Found two stale UUIDv5 duplicate snapshots.".to_string(),
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: "2026-12-05T12:00:05Z".to_string(),
                        metadata: None,
                    },
                ],
                artifacts: vec![
                    IngestArtifact {
                        relative_path: ".huma-native/antigravity/conversation.pb".to_string(),
                        artifact_kind: ArtifactKind::NativeMirror,
                        bytes: b"echo-test-pb-payload".to_vec(),
                        mime_type: Some("application/octet-stream".to_string()),
                    },
                    IngestArtifact {
                        relative_path: ".huma-native/antigravity/transcript.jsonl".to_string(),
                        artifact_kind: ArtifactKind::NativeMirror,
                        bytes: initial_transcript.as_bytes().to_vec(),
                        mime_type: Some("application/x-ndjson".to_string()),
                    },
                ],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();
        db.with_raw_connection(|conn| {
            conn.execute(
                "DELETE FROM local_head_bindings WHERE harness = 'antigravity' AND source_conversation_id = ?1",
                rusqlite::params![conv_id],
            )?;
            Ok(())
        })
        .unwrap();
        (out.session_id, out.head_id)
    };

    set_harness_auto_mirror(&paths, "antigravity", true).unwrap();
    let mirror_rep = engine
        .run_auto_mirror_pass(Some("antigravity"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("mirror remote antigravity session");
    assert_eq!(mirror_rep.mirrored_count, 1);

    let (db, _, _) = engine.open_store().unwrap();
    let rec_initial = db
        .find_auto_mirror_by_target_conv("antigravity", conv_id)
        .unwrap()
        .expect("auto mirror record");
    assert_eq!(rec_initial.target_turn_count, 2);
    let outbox_before = count_outbox_rows(&db);

    let transcript_path = ag_dir
        .join("brain")
        .join(conv_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    assert!(transcript_path.is_file(), "mirrored transcript.jsonl exists");
    let summary_db = ag_dir.join("conversation_summaries.db");

    // 1. Simulate Antigravity LS appending 3 internal System/Assistant checkpoint steps (NO User turn)
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&transcript_path)
            .unwrap();
        for line in [
            json!({
                "step_index": 2,
                "type": "CHECKPOINT",
                "created_at": "2026-12-05T12:05:00Z",
                "content": "LS checkpoint step 101"
            }),
            json!({
                "step_index": 3,
                "type": "SYSTEM_MESSAGE",
                "created_at": "2026-12-05T12:05:01Z",
                "content": "LS internal event step 15"
            }),
            json!({
                "step_index": 4,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-05T12:05:02Z",
                "content": "Internal background summary step 132"
            }),
        ] {
            writeln!(f, "{line}").unwrap();
        }
    }
    upsert_conversation_summary_row(
        &summary_db,
        &UpsertConversationSummaryRowInput {
            conversation_id: conv_id,
            title: "Diagnose mmp sidebar duplicates",
            preview: "preview",
            step_count: 5,
            last_modified_time: "2026-12-05T12:05:02Z",
            last_user_input_time: Some("2026-12-05T12:00:01Z"),
            last_user_input_step_index: Some(0),
            workspace_uris: "[]",
            status: "CASCADE_RUN_STATUS_IDLE",
            source: "",
            project_id: "outside-of-project",
            agent_name: "",
            parent_conversation_id: "",
            nesting_depth: 0,
            app_data_dir: "antigravity",
            raw_summary: b"",
            group_id: "",
        },
    )
    .unwrap();

    for force_flag in [false, true] {
        let ls_tick = engine
            .ingest_sessions(IngestSessionsParams {
                all: true,
                force: force_flag,
                ..Default::default()
            })
            .await
            .expect("ingest after LS internal steps");
        assert_eq!(ls_tick.created, 0, "force={force_flag}: no new session");
        assert_eq!(ls_tick.updated, 0, "force={force_flag}: no spurious fork");
        assert_eq!(
            db.list_heads(orig_sid).unwrap().len(),
            1,
            "force={force_flag}: must NOT create a fork for non-user internal LS steps"
        );
        assert_eq!(count_outbox_rows(&db), outbox_before);
    }

    let rec_after_ls = db
        .find_auto_mirror_by_target_conv("antigravity", conv_id)
        .unwrap()
        .expect("updated mirror record");
    assert_eq!(
        rec_after_ls.target_turn_count, 5,
        "target_turn_count watermark should advance past internal LS steps"
    );

    // 2. Now the user appends a REAL non-empty `TurnRole::User` follow-up -> MUST create an explicit fork!
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&transcript_path)
            .unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "step_index": 5,
                "type": "USER_INPUT",
                "created_at": "2026-12-05T12:10:00Z",
                "content": "Now clean up the duplicate CLI mirrors too."
            })
        )
        .unwrap();
    }
    upsert_conversation_summary_row(
        &summary_db,
        &UpsertConversationSummaryRowInput {
            conversation_id: conv_id,
            title: "Diagnose mmp sidebar duplicates",
            preview: "preview",
            step_count: 6,
            last_modified_time: "2026-12-05T12:10:00Z",
            last_user_input_time: Some("2026-12-05T12:10:00Z"),
            last_user_input_step_index: Some(5),
            workspace_uris: "[]",
            status: "CASCADE_RUN_STATUS_IDLE",
            source: "",
            project_id: "outside-of-project",
            agent_name: "",
            parent_conversation_id: "",
            nesting_depth: 0,
            app_data_dir: "antigravity",
            raw_summary: b"",
            group_id: "",
        },
    )
    .unwrap();

    let user_tick = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            force: false,
            ..Default::default()
        })
        .await
        .expect("ingest after real user turn");
    assert_eq!(user_tick.created, 0);
    assert_eq!(user_tick.updated, 1);
    assert_eq!(user_tick.total_turns_added, 1);
    assert_eq!(db.count_sessions(None).unwrap(), 1);

    let heads = db.list_heads(orig_sid).unwrap();
    assert_eq!(heads.len(), 2, "real user turn MUST create explicit fork head");
    let orig_head = heads.iter().find(|h| h.head_id == orig_hid).unwrap();
    assert_eq!(orig_head.turn_count, 2);
    let fork_head = heads.iter().find(|h| h.head_id != orig_hid).unwrap();
    assert_eq!(
        fork_head.forked_from.as_ref().map(|f| f.head_id.as_str()),
        Some(orig_hid.as_str())
    );
    let fork_chain = db.get_head_turn_chain(orig_sid, &fork_head.head_id).unwrap();
    assert_eq!(fork_chain.len(), 3);
    assert!(fork_chain[2]
        .content
        .contains("Now clean up the duplicate CLI mirrors too."));
}

#[tokio::test]
async fn v231_personal_dlp_backfills_previously_redacted_binary_mirror_once() {
    use huma_adapters::tier1::antigravity::native_mirror::{
        upsert_conversation_summary_row, UpsertConversationSummaryRowInput,
    };
    use huma_core::ingest::{ingest_exported_session, IngestArtifact, IngestRequest};
    use huma_core::model::{ArtifactKind, LocalHeadBinding, SnapshotKind};

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let ag_dir = home.join(".gemini").join("antigravity");
    let conv_dir = ag_dir.join("conversations");
    fs::create_dir_all(&conv_dir).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-v231-dlp-bf"), Some("V231 DLP Mac"))
        .await
        .expect("init_huma");

    let summary_db = ag_dir.join("conversation_summaries.db");
    let fake_secret = ["ghp", "_0123456789abcdefghijklmnopqrstuvwxyzABCD"].concat();
    let secret_pb = format!("antigravity-pb-with-{fake_secret}").into_bytes();

    // Case 1: fully stripped (`has_native_mirror = false, native_mirror_redacted = true`)
    // Case 2: partially stripped (`has_native_mirror = true, native_mirror_redacted = true`)
    let conv_full = "d4444444-4444-4444-8444-444444444401";
    let conv_partial = "d4444444-4444-4444-8444-444444444402";

    let (db, cas, clock) = engine.open_store().unwrap();
    let dlp = huma_core::dlp::DefaultDlpScanner::new();
    let enterprise_policy = huma_core::traits::DlpPolicy::enterprise_default();

    let mut seeded = Vec::new();
    for (cid, include_clean_extra, ts) in [
        (conv_full, false, "2026-12-05T13:00:00Z"),
        (conv_partial, true, "2026-12-05T13:05:00Z"),
    ] {
        fs::write(conv_dir.join(format!("{cid}.pb")), &secret_pb).unwrap();
        upsert_conversation_summary_row(
            &summary_db,
            &UpsertConversationSummaryRowInput {
                conversation_id: cid,
                title: "Previously Redacted AG Session",
                preview: "redacted preview",
                step_count: 7,
                last_modified_time: ts,
                last_user_input_time: Some(ts),
                last_user_input_step_index: Some(0),
                workspace_uris: "[]",
                status: "CASCADE_RUN_STATUS_IDLE",
                source: "",
                project_id: "outside-of-project",
                agent_name: "",
                parent_conversation_id: "",
                nesting_depth: 0,
                app_data_dir: "antigravity",
                raw_summary: b"",
                group_id: "",
            },
        )
        .unwrap();

        let mut artifacts = vec![IngestArtifact {
            relative_path: ".huma-native/antigravity/conversation.pb".to_string(),
            artifact_kind: ArtifactKind::NativeMirror,
            bytes: secret_pb.clone(),
            mime_type: Some("application/octet-stream".to_string()),
        }];
        if include_clean_extra {
            artifacts.push(IngestArtifact {
                relative_path: ".huma-native/antigravity/summary.json".to_string(),
                artifact_kind: ArtifactKind::NativeMirror,
                bytes: br#"{"title":"clean summary"}"#.to_vec(),
                mime_type: Some("application/json".to_string()),
            });
        }

        let prior = ingest_exported_session(
            &IngestRequest {
                device_id: "dev-v231-dlp-bf".to_string(),
                harness: huma_core::ids::HarnessId::Antigravity,
                conversation_id: Some(cid.to_string()),
                title: "Previously Redacted AG Session".to_string(),
                created_at: ts.to_string(),
                updated_at: ts.to_string(),
                source_mtime_ms: Some(i64::MAX / 2),
                turns: Vec::new(),
                artifacts,
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &enterprise_policy,
        )
        .unwrap();

        let h_before = db.get_head(prior.session_id, &prior.head_id).unwrap().unwrap();
        assert_eq!(h_before.has_native_mirror, include_clean_extra);
        assert!(h_before.native_mirror_redacted);

        db.upsert_binding(&LocalHeadBinding {
            harness: huma_core::ids::HarnessId::Antigravity,
            source_conversation_id: cid.to_string(),
            session_id: prior.session_id,
            head_id: prior.head_id.clone(),
            bound_project_id: prior.project_id.clone(),
            last_ingested_mtime_ms: Some(i64::MAX / 2),
            last_ingested_turn_cnt: 999,
            bound_at: ts.to_string(),
        })
        .unwrap();

        seeded.push((prior.session_id, prior.head_id));
    }

    // 1. Under explicit enterprise `StripMirror`, previously redacted heads must NOT backfill
    let mut cfg = crate::config::read_json_object(&paths.config_path).unwrap();
    cfg.insert("dlpPolicy".to_string(), json!({ "binaryAction": "strip" }));
    write_json_atomic(&paths.config_path, &Value::Object(cfg.clone()), 0o644).unwrap();
    let strip_batch = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            include_native_mirror: false,
            snapshot_kind: Some(SnapshotKind::Auto),
            force: false,
            ..Default::default()
        })
        .await
        .expect("strip policy ingest");
    assert_eq!(strip_batch.updated, 0);

    // 2. Restore personal default (`AllowWithWarning`): both redacted heads MUST backfill ONCE!
    cfg.remove("dlpPolicy");
    write_json_atomic(&paths.config_path, &Value::Object(cfg), 0o644).unwrap();

    let backfill_batch = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            include_native_mirror: false,
            snapshot_kind: Some(SnapshotKind::Auto),
            force: false,
            ..Default::default()
        })
        .await
        .expect("personal DLP backfill ingest");
    assert_eq!(backfill_batch.created, 0);
    assert_eq!(
        backfill_batch.updated, 2,
        "both fully and partially DLP-redacted Antigravity heads must backfill under AllowWithWarning"
    );
    assert!(backfill_batch.total_artifacts_written >= 2);

    for (sid, hid) in &seeded {
        let h_after = db.get_head(*sid, hid).unwrap().unwrap();
        assert!(h_after.has_native_mirror);
        assert!(h_after.native_mirror_hydrated);
        assert!(
            !h_after.native_mirror_redacted,
            "native_mirror_redacted MUST reset to false after AllowWithWarning backfill"
        );
    }

    // 3. Second daemon tick MUST be a strict no-op (no infinite re-ingest loop even with secret
    //    bytes and raw `step_count = 7 > exported turns = 0`)!
    let outbox_after_backfill = count_outbox_rows(&db);
    let second_batch = engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            include_native_mirror: false,
            snapshot_kind: Some(SnapshotKind::Auto),
            force: false,
            ..Default::default()
        })
        .await
        .expect("second daemon tick after backfill");
    assert_eq!(second_batch.created, 0);
    assert_eq!(second_batch.updated, 0);
    assert_eq!(second_batch.total_artifacts_written, 0);
    assert_eq!(count_outbox_rows(&db), outbox_after_backfill);
}

#[tokio::test]
async fn v231_cross_agent_top25_not_starved_by_30_zero_user_turn_swarm_sessions() {
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{SnapshotKind, TurnRole, TurnStatus, TurnType};

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(home.join(".claude").join("projects")).unwrap();
    fs::create_dir_all(home.join(".pi").join("agent").join("sessions")).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-v231-starve"), Some("V231 Starve Mac"))
        .await
        .expect("init_huma");

    {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();

        // 5 OLDER real remote Antigravity sessions (10:01..=10:05) with non-empty User turns
        for idx in 1..=5usize {
            let cid = format!("e5555555-5555-4555-8555-55555555550{idx}");
            ingest_exported_session(
                &IngestRequest {
                    device_id: "remote-swarm-starve".to_string(),
                    harness: huma_core::ids::HarnessId::Antigravity,
                    conversation_id: Some(cid),
                    title: format!("Older Real Session #{idx}"),
                    created_at: format!("2026-12-05T10:0{idx}:00Z"),
                    updated_at: format!("2026-12-05T10:0{idx}:10Z"),
                    turns: vec![
                        IngestTurn {
                            step_index: Some(0),
                            role: TurnRole::User,
                            turn_type: TurnType::Message,
                            content: format!("Real user request #{idx}"),
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: format!("2026-12-05T10:0{idx}:01Z"),
                            metadata: None,
                        },
                        IngestTurn {
                            step_index: Some(1),
                            role: TurnRole::Assistant,
                            turn_type: TurnType::Message,
                            content: format!("Real assistant reply #{idx}"),
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: format!("2026-12-05T10:0{idx}:05Z"),
                            metadata: None,
                        },
                    ],
                    artifacts: Vec::new(),
                    snapshot_kind: SnapshotKind::HeadLatest,
                    ..Default::default()
                },
                &db,
                cas.as_ref(),
                &clock,
                &dlp,
                &policy,
            )
            .unwrap();
        }

        // 30 NEWER 0-user-turn / whitespace-only swarm worker sessions (10:06..=10:35)
        for idx in 6..=35usize {
            let cid = format!("e5555555-5555-4555-8555-5555555555{idx:02}");
            let turns = if idx % 3 == 0 {
                vec![
                    IngestTurn {
                        step_index: Some(0),
                        role: TurnRole::User,
                        turn_type: TurnType::Message,
                        content: " \t\r\n ".to_string(),
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: format!("2026-12-05T10:{idx:02}:01Z"),
                        metadata: None,
                    },
                    IngestTurn {
                        step_index: Some(1),
                        role: TurnRole::Assistant,
                        turn_type: TurnType::Message,
                        content: format!("Whitespace worker reply #{idx}"),
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: format!("2026-12-05T10:{idx:02}:05Z"),
                        metadata: None,
                    },
                ]
            } else {
                vec![
                    IngestTurn {
                        step_index: Some(0),
                        role: TurnRole::System,
                        turn_type: TurnType::SystemEvent,
                        content: format!("Swarm brief #{idx}"),
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: format!("2026-12-05T10:{idx:02}:01Z"),
                        metadata: None,
                    },
                    IngestTurn {
                        step_index: Some(1),
                        role: TurnRole::Assistant,
                        turn_type: TurnType::Message,
                        content: format!("Assistant-only worker #{idx}"),
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: format!("2026-12-05T10:{idx:02}:05Z"),
                        metadata: None,
                    },
                ]
            };
            ingest_exported_session(
                &IngestRequest {
                    device_id: "remote-swarm-starve".to_string(),
                    harness: huma_core::ids::HarnessId::Antigravity,
                    conversation_id: Some(cid),
                    title: format!("Antigravity Session e55555{idx:02}"),
                    created_at: format!("2026-12-05T10:{idx:02}:00Z"),
                    updated_at: format!("2026-12-05T10:{idx:02}:10Z"),
                    turns,
                    artifacts: Vec::new(),
                    snapshot_kind: SnapshotKind::HeadLatest,
                    ..Default::default()
                },
                &db,
                cas.as_ref(),
                &clock,
                &dlp,
                &policy,
            )
            .unwrap();
        }

        db.with_raw_connection(|conn| {
            conn.execute(
                "DELETE FROM local_head_bindings WHERE harness = 'antigravity'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    }

    set_harness_auto_mirror(&paths, "claude-code", true).unwrap();
    set_harness_auto_mirror(&paths, "pi", true).unwrap();

    // With DEFAULT_AUTO_MIRROR_PER_CYCLE = 25, all 5 older real sessions MUST be mirrored in ONE
    // pass without being starved by the 30 newer 0-user-turn swarm workers!
    let rep = engine
        .run_auto_mirror_pass(None, DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("run single auto-mirror pass");
    assert_eq!(rep.failed_count, 0);
    assert_eq!(rep.skipped_count, 0);
    assert_eq!(rep.by_harness.get("claude-code").copied(), Some(5));
    assert_eq!(rep.by_harness.get("pi").copied(), Some(5));
    assert_eq!(rep.mirrored_count, 10);

    // Second pass is a strict 0-work no-op (zero repeated hydration/skips of the 30 swarm rows)
    let rep2 = engine
        .run_auto_mirror_pass(None, DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("second pass noop");
    assert_eq!(rep2.mirrored_count, 0);
    assert_eq!(rep2.skipped_count, 0);
    assert_eq!(rep2.failed_count, 0);
}

#[tokio::test]
async fn v233_mirror_skips_zero_step_db_but_mirrors_real_db_and_encrypted_pb() {
    use huma_adapters::tier1::antigravity::native_mirror::{
        ANTIGRAVITY_NATIVE_DB_KEY, ANTIGRAVITY_NATIVE_PB_KEY,
    };
    use huma_core::ingest::{ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn};
    use huma_core::model::{ArtifactKind, SnapshotKind, TurnRole, TurnStatus, TurnType};

    let build_conv_db = |conv_id: &str, with_step: bool| -> Vec<u8> {
        let t = TempDir::new().unwrap();
        let p = t.path().join("c.db");
        {
            let conn = rusqlite::Connection::open(&p).unwrap();
            conn.execute_batch(
                "CREATE TABLE trajectory_meta (cascade_id TEXT, trajectory_id TEXT);
                 CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type TEXT);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO trajectory_meta (cascade_id, trajectory_id) VALUES (?1, ?1)",
                [conv_id],
            )
            .unwrap();
            if with_step {
                conn.execute(
                    "INSERT INTO steps (idx, step_type) VALUES (0, 'USER_INPUT')",
                    [],
                )
                .unwrap();
            }
        }
        fs::read(&p).unwrap()
    };

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let agy_dir = home.join(".gemini").join("antigravity");
    fs::create_dir_all(agy_dir.join("conversations")).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-v233-step"), Some("V233 Step Mac"))
        .await
        .expect("init_huma");

    let empty_db_cid = "11111111-1111-4111-8111-111111111101";
    let real_db_cid = "11111111-1111-4111-8111-111111111102";
    let enc_pb_cid = "11111111-1111-4111-8111-111111111103";

    {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();

        // 1. 0-step Desktop `.db` stub -> MUST be skipped without writing file!
        ingest_exported_session(
            &IngestRequest {
                device_id: "remote-v233".to_string(),
                harness: huma_core::ids::HarnessId::Antigravity,
                conversation_id: Some(empty_db_cid.to_string()),
                title: "Antigravity Session 11111111".to_string(),
                created_at: "2026-12-05T10:01:00Z".to_string(),
                updated_at: "2026-12-05T10:01:00Z".to_string(),
                turns: Vec::new(),
                artifacts: vec![IngestArtifact {
                    relative_path: ANTIGRAVITY_NATIVE_DB_KEY.to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    bytes: build_conv_db(empty_db_cid, false),
                    mime_type: Some("application/x-sqlite3".to_string()),
                }],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();

        // 2. 1-step Desktop `.db` -> MUST be mirrored!
        ingest_exported_session(
            &IngestRequest {
                device_id: "remote-v233".to_string(),
                harness: huma_core::ids::HarnessId::Antigravity,
                conversation_id: Some(real_db_cid.to_string()),
                title: "Real Antigravity DB".to_string(),
                created_at: "2026-12-05T10:02:00Z".to_string(),
                updated_at: "2026-12-05T10:02:00Z".to_string(),
                turns: vec![IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "Hello Antigravity".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-05T10:02:00Z".to_string(),
                    metadata: None,
                }],
                artifacts: vec![IngestArtifact {
                    relative_path: ANTIGRAVITY_NATIVE_DB_KEY.to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    bytes: build_conv_db(real_db_cid, true),
                    mime_type: Some("application/x-sqlite3".to_string()),
                }],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();

        // 3. Encrypted `.pb` with 0 plaintext turns -> MUST NEVER be skipped!
        ingest_exported_session(
            &IngestRequest {
                device_id: "remote-v233".to_string(),
                harness: huma_core::ids::HarnessId::Antigravity,
                conversation_id: Some(enc_pb_cid.to_string()),
                title: "Encrypted Legacy Session".to_string(),
                created_at: "2026-12-05T10:03:00Z".to_string(),
                updated_at: "2026-12-05T10:03:00Z".to_string(),
                turns: Vec::new(),
                artifacts: vec![IngestArtifact {
                    relative_path: ANTIGRAVITY_NATIVE_PB_KEY.to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    bytes: b"encrypted-antigravity-pb-payload".to_vec(),
                    mime_type: Some("application/octet-stream".to_string()),
                }],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();

        db.with_raw_connection(|conn| {
            conn.execute(
                "DELETE FROM local_head_bindings WHERE harness = 'antigravity'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    }

    set_harness_auto_mirror(&paths, "antigravity", true).unwrap();
    let rep = engine
        .run_auto_mirror_pass(Some("antigravity"), 25)
        .await
        .expect("run antigravity mirror pass");
    assert_eq!(rep.failed_count, 0);
    assert_eq!(rep.skipped_count, 1);
    assert_eq!(rep.mirrored_count, 2);

    assert!(!agy_dir
        .join("conversations")
        .join(format!("{empty_db_cid}.db"))
        .exists());
    assert!(agy_dir
        .join("conversations")
        .join(format!("{real_db_cid}.db"))
        .is_file());
    assert!(agy_dir
        .join("conversations")
        .join(format!("{enc_pb_cid}.pb"))
        .is_file());
}

#[tokio::test]
async fn v233_clear_harness_auto_mirrors_safety_matrix() {
    use huma_adapters::tier1::antigravity::native_mirror::{
        AGY_CLI_NATIVE_DB_KEY, ANTIGRAVITY_NATIVE_DB_KEY,
    };
    use huma_adapters::tier1::antigravity::proto_wire::{
        list_summaries_state_conversation_ids, list_summaries_state_mod_time_ids,
    };
    use huma_core::ingest::{ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn};
    use huma_core::model::{ArtifactKind, SnapshotKind, TurnRole, TurnStatus, TurnType};
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering as StdOrdering};
    use std::sync::Arc;

    let build_conv_db = |conv_id: &str| -> Vec<u8> {
        let t = TempDir::new().unwrap();
        let p = t.path().join("c.db");
        {
            let conn = rusqlite::Connection::open(&p).unwrap();
            conn.execute_batch(
                "CREATE TABLE trajectory_meta (cascade_id TEXT, trajectory_id TEXT);
                 CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type TEXT);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO trajectory_meta (cascade_id, trajectory_id) VALUES (?1, ?1)",
                [conv_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps (idx, step_type) VALUES (0, 'USER_INPUT')",
                [],
            )
            .unwrap();
        }
        fs::read(&p).unwrap()
    };

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let claude_proj_dir = home.join(".claude").join("projects").join("-tmp-native");
    let agy_dir = home.join(".gemini").join("antigravity");
    let cli_dir = home.join(".gemini").join("antigravity-cli");
    fs::create_dir_all(&claude_proj_dir).unwrap();
    fs::create_dir_all(agy_dir.join("conversations")).unwrap();
    fs::create_dir_all(cli_dir.join("conversations")).unwrap();

    // Native unmirrored Claude Code session that MUST NEVER be deleted!
    let native_claude_id = "99999999-9999-4999-8999-999999999999";
    let native_claude_path = claude_proj_dir.join(format!("{native_claude_id}.jsonl"));
    fs::write(
        &native_claude_path,
        format!(
            "{{\"type\":\"user\",\"uuid\":\"u-nat\",\"sessionId\":\"{native_claude_id}\",\"cwd\":\"/tmp/native\",\"timestamp\":\"2026-12-05T08:00:00Z\",\"message\":{{\"role\":\"user\",\"content\":\"Native local prompt\"}}}}\n"
        ),
    )
    .unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-v233-clear"), Some("V233 Clear Mac"))
        .await
        .expect("init_huma");

    // Reject unknown harness slug cleanly
    let bad = engine.clear_harness_auto_mirrors("not-a-real-harness").await;
    assert!(bad.is_err());

    let c1_orig = "22222222-2222-4222-8222-222222222201";
    let c2_orig = "22222222-2222-4222-8222-222222222202";
    let agy_cid = "33333333-3333-4333-8333-333333333301";
    let cli_cid = "44444444-4444-4444-8444-444444444401";

    {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();

        for (cid, title) in [(c1_orig, "Unmodified Mirror"), (c2_orig, "User Replied Mirror")] {
            ingest_exported_session(
                &IngestRequest {
                    device_id: "remote-clear".to_string(),
                    harness: huma_core::ids::HarnessId::ClaudeCode,
                    conversation_id: Some(cid.to_string()),
                    title: title.to_string(),
                    created_at: "2026-12-05T09:00:00Z".to_string(),
                    updated_at: "2026-12-05T09:00:05Z".to_string(),
                    turns: vec![
                        IngestTurn {
                            step_index: Some(0),
                            role: TurnRole::User,
                            turn_type: TurnType::Message,
                            content: format!("Initial question for {title}"),
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: "2026-12-05T09:00:00Z".to_string(),
                            metadata: None,
                        },
                        IngestTurn {
                            step_index: Some(1),
                            role: TurnRole::Assistant,
                            turn_type: TurnType::Message,
                            content: format!("Initial answer for {title}"),
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: "2026-12-05T09:00:05Z".to_string(),
                            metadata: None,
                        },
                    ],
                    artifacts: Vec::new(),
                    snapshot_kind: SnapshotKind::HeadLatest,
                    ..Default::default()
                },
                &db,
                cas.as_ref(),
                &clock,
                &dlp,
                &policy,
            )
            .unwrap();
        }

        // Antigravity Desktop binary mirror
        ingest_exported_session(
            &IngestRequest {
                device_id: "remote-clear".to_string(),
                harness: huma_core::ids::HarnessId::Antigravity,
                conversation_id: Some(agy_cid.to_string()),
                title: "Desktop Mirrored Session".to_string(),
                created_at: "2026-12-05T09:10:00Z".to_string(),
                updated_at: "2026-12-05T09:10:05Z".to_string(),
                turns: vec![IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "Desktop prompt".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-05T09:10:00Z".to_string(),
                    metadata: None,
                }],
                artifacts: vec![IngestArtifact {
                    relative_path: ANTIGRAVITY_NATIVE_DB_KEY.to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    bytes: build_conv_db(agy_cid),
                    mime_type: Some("application/x-sqlite3".to_string()),
                }],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();

        // Agy-CLI binary mirror
        ingest_exported_session(
            &IngestRequest {
                device_id: "remote-clear".to_string(),
                harness: huma_core::ids::HarnessId::AgyCli,
                conversation_id: Some(cli_cid.to_string()),
                title: "CLI Mirrored Session".to_string(),
                created_at: "2026-12-05T09:20:00Z".to_string(),
                updated_at: "2026-12-05T09:20:05Z".to_string(),
                turns: vec![IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "CLI prompt".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-05T09:20:00Z".to_string(),
                    metadata: None,
                }],
                artifacts: vec![IngestArtifact {
                    relative_path: AGY_CLI_NATIVE_DB_KEY.to_string(),
                    artifact_kind: ArtifactKind::NativeMirror,
                    bytes: build_conv_db(cli_cid),
                    mime_type: Some("application/x-sqlite3".to_string()),
                }],
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();

        db.with_raw_connection(|conn| {
            conn.execute("DELETE FROM local_head_bindings", [])?;
            Ok(())
        })
        .unwrap();
    }

    set_harness_auto_mirror(&paths, "claude-code", true).unwrap();
    let claude_mirror = engine
        .run_auto_mirror_pass(Some("claude-code"), 25)
        .await
        .expect("mirror claude-code");
    assert_eq!(claude_mirror.mirrored_count, 4); // c1, c2, agy_cid, cli_cid (cross-agent!)

    // Find the mirrored JSONL file for `c2_orig` and append a genuine new user reply!
    let find_claude_jsonl = |cid: &str| -> std::path::PathBuf {
        for entry in fs::read_dir(home.join(".claude").join("projects")).unwrap() {
            let p = entry.unwrap().path().join(format!("{cid}.jsonl"));
            if p.is_file() {
                return p;
            }
        }
        panic!("missing mirrored claude jsonl for {cid}");
    };
    let c1_path = find_claude_jsonl(c1_orig);
    let c2_path = find_claude_jsonl(c2_orig);
    {
        let mut f = fs::OpenOptions::new().append(true).open(&c2_path).unwrap();
        writeln!(
            f,
            "{{\"type\":\"user\",\"uuid\":\"u-followup\",\"parentUuid\":null,\"sessionId\":\"{c2_orig}\",\"cwd\":\"/tmp\",\"timestamp\":\"2026-12-05T12:00:00Z\",\"message\":{{\"role\":\"user\",\"content\":\"User follow-up reply!\"}}}}"
        )
        .unwrap();
    }

    // Clear `claude-code` mirrors: 3 unmodified removed, 1 user-replied kept, native untouched!
    let cleared_claude = engine
        .clear_harness_auto_mirrors("claude-code")
        .await
        .expect("clear claude-code");
    assert_eq!(cleared_claude.harness, "claude-code");
    assert!(!cleared_claude.antigravity_running);
    assert_eq!(cleared_claude.removed_count, 3);
    assert_eq!(cleared_claude.kept_modified_count, 1);
    assert!(cleared_claude.freed_bytes > 0);
    assert!(!c1_path.exists(), "unmodified mirror must be removed");
    assert!(c2_path.is_file(), "user-modified mirror must be kept");
    assert!(
        native_claude_path.is_file(),
        "native unmirrored session must NEVER be deleted"
    );

    {
        let (db, _, _) = engine.open_store().unwrap();
        let rem = db.list_auto_mirror_records_for_harness("claude-code").unwrap();
        assert_eq!(rem.len(), 1);
        assert_eq!(rem[0].target_conversation_id, c2_orig);
        assert!(db
            .find_binding(huma_core::ids::HarnessId::ClaudeCode, c1_orig)
            .unwrap()
            .is_none());
        assert!(db
            .find_binding(huma_core::ids::HarnessId::ClaudeCode, c2_orig)
            .unwrap()
            .is_some());
    }

    // Mirror `agy-cli` first (before Desktop has `cli_cid`), then mirror a matching same-ID file
    // in Desktop `~/.gemini/antigravity/conversations/<cli_cid>.db` to prove `clear_harness_auto_mirrors("agy-cli")`
    // NEVER touches `~/.gemini/antigravity/`.
    set_harness_auto_mirror(&paths, "agy-cli", true).unwrap();
    let cli_mirror = engine
        .run_auto_mirror_pass(Some("agy-cli"), 25)
        .await
        .expect("mirror agy-cli");
    assert_eq!(cli_mirror.mirrored_count, 1);
    let cli_db_file = cli_dir.join("conversations").join(format!("{cli_cid}.db"));
    let desktop_same_id_file = agy_dir.join("conversations").join(format!("{cli_cid}.db"));
    assert!(cli_db_file.is_file());
    fs::write(&desktop_same_id_file, b"precious-desktop-copy").unwrap();

    let cleared_cli = engine
        .clear_harness_auto_mirrors("agy-cli")
        .await
        .expect("clear agy-cli");
    assert_eq!(cleared_cli.removed_count, 1);
    assert_eq!(cleared_cli.kept_modified_count, 0);
    assert!(cleared_cli.freed_bytes > 0);
    assert!(!cli_db_file.exists());
    assert_eq!(
        fs::read(&desktop_same_id_file).unwrap(),
        b"precious-desktop-copy"
    );
    fs::remove_file(&desktop_same_id_file).unwrap();

    // Mirror Desktop `antigravity`
    set_harness_auto_mirror(&paths, "antigravity", true).unwrap();
    let agy_mirror = engine
        .run_auto_mirror_pass(Some("antigravity"), 25)
        .await
        .expect("mirror antigravity");
    assert_eq!(agy_mirror.mirrored_count, 2); // agy_cid + cli_cid

    // When `language_server` is active -> refuses deletion and reports `antigravity_running: true`
    let ls_active = Arc::new(AtomicBool::new(true));
    let ls_flag = Arc::clone(&ls_active);
    engine.set_antigravity_ls_running_hook(Some(Arc::new(move || {
        ls_flag.load(StdOrdering::SeqCst)
    })));

    let blocked = engine
        .clear_harness_auto_mirrors("antigravity")
        .await
        .expect("blocked clear when LS running");
    assert!(blocked.antigravity_running);
    assert_eq!(blocked.removed_count, 0);
    assert_eq!(blocked.kept_modified_count, 2);
    assert_eq!(blocked.freed_bytes, 0);
    assert!(agy_dir
        .join("conversations")
        .join(format!("{agy_cid}.db"))
        .is_file());

    // Stop LS -> clears both Desktop mirrors & prunes `conversation_summaries.db` + proto `f1`/`f2`
    ls_active.store(false, StdOrdering::SeqCst);
    let cleared_agy = engine
        .clear_harness_auto_mirrors("antigravity")
        .await
        .expect("clear antigravity when LS stopped");
    assert!(!cleared_agy.antigravity_running);
    assert_eq!(cleared_agy.removed_count, 2);
    assert_eq!(cleared_agy.kept_modified_count, 0);
    assert!(cleared_agy.freed_bytes > 0);
    assert!(!agy_dir
        .join("conversations")
        .join(format!("{agy_cid}.db"))
        .exists());
    assert!(!agy_dir
        .join("conversations")
        .join(format!("{cli_cid}.db"))
        .exists());

    let proto_bytes = fs::read(agy_dir.join(huma_adapters::DESKTOP_SUMMARIES_PROTO_FILENAME)).unwrap();
    assert!(list_summaries_state_conversation_ids(&proto_bytes)
        .unwrap()
        .is_empty());
    assert!(list_summaries_state_mod_time_ids(&proto_bytes)
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn v233_clear_antigravity_cleans_brain_prevents_echo_reingest_blocks_symlinks_and_supports_gemini_cli_home()
{
    use huma_adapters::tier1::antigravity::native_mirror::{
        AGY_CLI_NATIVE_DB_KEY, ANTIGRAVITY_NATIVE_DB_KEY, ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY,
    };
    use huma_core::ingest::{ingest_exported_session, IngestArtifact, IngestRequest, IngestTurn};
    use huma_core::model::{ArtifactKind, SnapshotKind, TurnRole, TurnStatus, TurnType};

    let build_conv_db = |conv_id: &str| -> Vec<u8> {
        let t = TempDir::new().unwrap();
        let p = t.path().join("c.db");
        {
            let conn = rusqlite::Connection::open(&p).unwrap();
            conn.execute_batch(
                "CREATE TABLE trajectory_meta (cascade_id TEXT, trajectory_id TEXT);
                 CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type TEXT);
                 CREATE TABLE trajectory_metadata_blob (id TEXT PRIMARY KEY, data BLOB);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO trajectory_meta (cascade_id, trajectory_id) VALUES (?1, ?1)",
                [conv_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO steps (idx, step_type) VALUES (0, 'USER_INPUT')",
                [],
            )
            .unwrap();
        }
        fs::read(&p).unwrap()
    };

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let custom_gemini_home = tmp.path().join("custom-gemini-home");
    let agy_dir = home.join(".gemini").join("antigravity");
    let cli_dir = home.join(".gemini").join("antigravity-cli");
    fs::create_dir_all(agy_dir.join("conversations")).unwrap();
    fs::create_dir_all(cli_dir.join("conversations")).unwrap();
    fs::create_dir_all(custom_gemini_home.join(".gemini").join("tmp")).unwrap();

    // Native unmirrored `brain/<native_id>/` dirs that MUST remain completely untouched.
    let native_cli_brain = cli_dir.join("brain").join("native-cli-keep");
    let native_agy_brain = agy_dir.join("brain").join("native-agy-keep");
    fs::create_dir_all(&native_cli_brain).unwrap();
    fs::create_dir_all(&native_agy_brain).unwrap();
    fs::write(native_cli_brain.join("notes.md"), b"keep cli native").unwrap();
    fs::write(native_agy_brain.join("notes.md"), b"keep agy native").unwrap();

    let env = AdapterEnv::with_home(&home).with_env(
        "GEMINI_CLI_HOME",
        custom_gemini_home.to_string_lossy().as_ref(),
    );
    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), env);
    engine
        .init_huma(None, Some("dev-v233-brain"), Some("V233 Brain Mac"))
        .await
        .expect("init_huma");

    let cli_with_db = "55555555-5555-4555-8555-555555555501";
    let cli_brain_only = "55555555-5555-4555-8555-555555555502";
    let agy_clean = "66666666-6666-4666-8666-666666666601";
    let agy_symlink = "66666666-6666-4666-8666-666666666602";
    let transcript_line =
        "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"text\":\"Mirrored prompt\",\"timestamp\":\"2026-12-05T10:00:00Z\"}\n";

    {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();

        for (cid, title) in [
            (cli_with_db, "CLI With DB And Brain"),
            (cli_brain_only, "CLI Quarantined DB Brain Only"),
        ] {
            ingest_exported_session(
                &IngestRequest {
                    device_id: "remote-brain".to_string(),
                    harness: huma_core::ids::HarnessId::AgyCli,
                    conversation_id: Some(cid.to_string()),
                    title: title.to_string(),
                    created_at: "2026-12-05T10:00:00Z".to_string(),
                    updated_at: "2026-12-05T10:00:05Z".to_string(),
                    turns: vec![IngestTurn {
                        step_index: Some(0),
                        role: TurnRole::User,
                        turn_type: TurnType::Message,
                        content: "Mirrored prompt".to_string(),
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: "2026-12-05T10:00:00Z".to_string(),
                        metadata: None,
                    }],
                    artifacts: vec![
                        IngestArtifact {
                            relative_path: AGY_CLI_NATIVE_DB_KEY.to_string(),
                            artifact_kind: ArtifactKind::NativeMirror,
                            bytes: build_conv_db(cid),
                            mime_type: Some("application/x-sqlite3".to_string()),
                        },
                        IngestArtifact {
                            relative_path: "plan.md".to_string(),
                            artifact_kind: ArtifactKind::User,
                            bytes: b"# Plan artifact bytes\n".to_vec(),
                            mime_type: Some("text/markdown".to_string()),
                        },
                    ],
                    snapshot_kind: SnapshotKind::HeadLatest,
                    ..Default::default()
                },
                &db,
                cas.as_ref(),
                &clock,
                &dlp,
                &policy,
            )
            .unwrap();
        }

        for (cid, title) in [(agy_clean, "Desktop Clean"), (agy_symlink, "Desktop Symlink")] {
            ingest_exported_session(
                &IngestRequest {
                    device_id: "remote-brain".to_string(),
                    harness: huma_core::ids::HarnessId::Antigravity,
                    conversation_id: Some(cid.to_string()),
                    title: title.to_string(),
                    created_at: "2026-12-05T10:10:00Z".to_string(),
                    updated_at: "2026-12-05T10:10:05Z".to_string(),
                    turns: vec![IngestTurn {
                        step_index: Some(0),
                        role: TurnRole::User,
                        turn_type: TurnType::Message,
                        content: "Mirrored prompt".to_string(),
                        thinking: None,
                        tool_calls: Vec::new(),
                        model: None,
                        status: TurnStatus::Completed,
                        usage: None,
                        code_provenance: None,
                        created_at: "2026-12-05T10:10:00Z".to_string(),
                        metadata: None,
                    }],
                    artifacts: vec![
                        IngestArtifact {
                            relative_path: ANTIGRAVITY_NATIVE_DB_KEY.to_string(),
                            artifact_kind: ArtifactKind::NativeMirror,
                            bytes: build_conv_db(cid),
                            mime_type: Some("application/x-sqlite3".to_string()),
                        },
                        IngestArtifact {
                            relative_path: ANTIGRAVITY_NATIVE_TRANSCRIPT_KEY.to_string(),
                            artifact_kind: ArtifactKind::NativeMirror,
                            bytes: transcript_line.as_bytes().to_vec(),
                            mime_type: Some("application/x-ndjson".to_string()),
                        },
                        IngestArtifact {
                            relative_path: "walkthrough.md".to_string(),
                            artifact_kind: ArtifactKind::User,
                            bytes: b"# Walkthrough bytes\n".to_vec(),
                            mime_type: Some("text/markdown".to_string()),
                        },
                    ],
                    snapshot_kind: SnapshotKind::HeadLatest,
                    ..Default::default()
                },
                &db,
                cas.as_ref(),
                &clock,
                &dlp,
                &policy,
            )
            .unwrap();
        }

        db.with_raw_connection(|conn| {
            conn.execute("DELETE FROM local_head_bindings", [])?;
            Ok(())
        })
        .unwrap();
    }

    // 1. Mirror `agy-cli`, simulate 1 quarantined `.db` leaving only `brain/<id>/transcript.jsonl`.
    set_harness_auto_mirror(&paths, "agy-cli", true).unwrap();
    let cli_pass = engine
        .run_auto_mirror_pass(Some("agy-cli"), 25)
        .await
        .expect("mirror agy-cli");
    assert_eq!(cli_pass.mirrored_count, 2);
    assert!(cli_dir
        .join("brain")
        .join(cli_with_db)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
        .is_file());
    fs::remove_file(cli_dir.join("conversations").join(format!("{cli_brain_only}.db"))).unwrap();
    let brain_only_size = fs::metadata(
        cli_dir
            .join("brain")
            .join(cli_brain_only)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl"),
    )
    .unwrap()
    .len();
    assert!(brain_only_size > 0);

    // Clear `agy-cli`: both `brain/<id>/` trees must be removed, `freed_bytes` includes brain data,
    // native `brain/native-cli-keep/` stays intact, and subsequent capture does NOT re-ingest!
    let cleared_cli = engine
        .clear_harness_auto_mirrors("agy-cli")
        .await
        .expect("clear agy-cli");
    assert_eq!(cleared_cli.removed_count, 2);
    assert_eq!(cleared_cli.kept_modified_count, 0);
    assert!(cleared_cli.freed_bytes > brain_only_size);
    assert!(!cli_dir.join("brain").join(cli_with_db).exists());
    assert!(!cli_dir.join("brain").join(cli_brain_only).exists());
    assert!(native_cli_brain.join("notes.md").is_file());

    let reingest_cli = engine
        .ingest_sessions(IngestSessionsParams {
            harness: Some("agy-cli".to_string()),
            include_native_mirror: false,
            snapshot_kind: Some(SnapshotKind::Auto),
            ..Default::default()
        })
        .await
        .expect("reingest agy-cli");
    assert_eq!(reingest_cli.created, 0, "cleared agy-cli brain must not re-ingest");
    assert_eq!(reingest_cli.updated, 0, "cleared agy-cli brain must not fork/update");

    // 2. Mirror `antigravity`, inject a symlink inside `agy_symlink`'s brain dir (Unix), verify
    //    `agy_symlink` aborts BEFORE unlinking its `.db`, while `agy_clean` is fully removed
    //    (including `brain/<agy_clean>/`) and does NOT re-ingest!
    set_harness_auto_mirror(&paths, "agy-cli", false).unwrap();
    set_harness_auto_mirror(&paths, "antigravity", true).unwrap();
    let agy_pass = engine
        .run_auto_mirror_pass(Some("antigravity"), 25)
        .await
        .expect("mirror antigravity");
    assert_eq!(agy_pass.mirrored_count, 4); // 2 antigravity + 2 agy-cli heads

    let outside_secret = tmp.path().join("outside-secret.txt");
    fs::write(&outside_secret, b"must-not-delete").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        &outside_secret,
        agy_dir.join("brain").join(agy_symlink).join("escape_link"),
    )
    .unwrap();

    let cleared_agy = engine
        .clear_harness_auto_mirrors("antigravity")
        .await
        .expect("clear antigravity");
    #[cfg(unix)]
    {
        assert_eq!(cleared_agy.removed_count, 3);
        assert_eq!(cleared_agy.kept_modified_count, 1);
        assert!(
            agy_dir
                .join("conversations")
                .join(format!("{agy_symlink}.db"))
                .is_file(),
            "symlink inside brain/<id> must abort BEFORE unlinking conversations/<id>.db"
        );
        assert!(outside_secret.is_file());
    }
    #[cfg(not(unix))]
    {
        assert_eq!(cleared_agy.removed_count, 4);
        assert_eq!(cleared_agy.kept_modified_count, 0);
    }
    assert!(!agy_dir.join("brain").join(agy_clean).exists());
    assert!(native_agy_brain.join("notes.md").is_file());

    let reingest_agy = engine
        .ingest_sessions(IngestSessionsParams {
            harness: Some("antigravity".to_string()),
            include_native_mirror: false,
            snapshot_kind: Some(SnapshotKind::Auto),
            ..Default::default()
        })
        .await
        .expect("reingest antigravity");
    assert_eq!(reingest_agy.created, 0, "cleared antigravity brain must not re-ingest");
    assert_eq!(reingest_agy.updated, 0, "cleared antigravity brain must not fork/update");

    // 3. `gemini-cli` with `GEMINI_CLI_HOME` resolves `<GEMINI_CLI_HOME>/.gemini/tmp/...`!
    set_harness_auto_mirror(&paths, "antigravity", false).unwrap();
    set_harness_auto_mirror(&paths, "gemini-cli", true).unwrap();
    // Seed a tiny placeholder chats file so `GeminiCliAdapter::detect` recognizes `GEMINI_CLI_HOME`.
    let seed_chats = custom_gemini_home
        .join(".gemini")
        .join("tmp")
        .join("native-proj")
        .join("chats");
    fs::create_dir_all(&seed_chats).unwrap();
    let native_gemini = seed_chats.join("session-2026-12-05T08-00-native01.json");
    fs::write(
        &native_gemini,
        "{\"sessionId\":\"native01\",\"messages\":[{\"type\":\"user\",\"content\":\"hi\"}]}",
    )
    .unwrap();

    let gem_pass = engine
        .run_auto_mirror_pass(Some("gemini-cli"), 25)
        .await
        .expect("mirror gemini-cli");
    assert_eq!(gem_pass.mirrored_count, 4);

    let cleared_gem = engine
        .clear_harness_auto_mirrors("gemini-cli")
        .await
        .expect("clear gemini-cli under GEMINI_CLI_HOME");
    assert_eq!(cleared_gem.removed_count, 4);
    assert_eq!(cleared_gem.kept_modified_count, 0);
    assert!(cleared_gem.freed_bytes > 0);
    assert!(
        native_gemini.is_file(),
        "native gemini-cli session under GEMINI_CLI_HOME must remain intact"
    );
}

#[tokio::test]
async fn auto_mirror_mode_resolution_defaults_clamping_and_legacy_compat() {
    // 1. Enum serde kebab-case contract
    assert_eq!(serde_json::to_value(AutoMirrorMode::Off).unwrap(), json!("off"));
    assert_eq!(
        serde_json::to_value(AutoMirrorMode::SameHarness).unwrap(),
        json!("same-harness")
    );
    assert_eq!(
        serde_json::to_value(AutoMirrorMode::CrossAgent).unwrap(),
        json!("cross-agent")
    );
    assert_eq!(
        serde_json::from_value::<AutoMirrorMode>(json!("same-harness")).unwrap(),
        AutoMirrorMode::SameHarness
    );
    assert!(AutoMirrorMode::parse_str("invalid-mode").is_none());

    // 2. Pure resolution rules (unconfigured, legacy bool, explicit autoMirrorMode, clamping)
    assert_eq!(
        resolve_harness_auto_mirror_mode("claude-code", None),
        AutoMirrorMode::SameHarness
    );
    assert_eq!(
        resolve_harness_auto_mirror_mode("antigravity", None),
        AutoMirrorMode::SameHarness
    );
    assert_eq!(
        resolve_harness_auto_mirror_mode("agy-cli", None),
        AutoMirrorMode::SameHarness
    );
    assert_eq!(
        resolve_harness_auto_mirror_mode("cline", None),
        AutoMirrorMode::Off
    );
    assert_eq!(
        resolve_harness_auto_mirror_mode("claude-desktop", Some(&json!({ "autoMirror": true }))),
        AutoMirrorMode::Off
    );
    assert_eq!(
        resolve_harness_auto_mirror_mode(
            "claude-desktop",
            Some(&json!({ "autoMirrorMode": "cross-agent" }))
        ),
        AutoMirrorMode::Off
    );
    assert_eq!(
        resolve_harness_auto_mirror_mode("claude-code", Some(&json!({ "autoMirror": true }))),
        AutoMirrorMode::CrossAgent
    );
    assert_eq!(
        resolve_harness_auto_mirror_mode("claude-code", Some(&json!({ "autoMirror": false }))),
        AutoMirrorMode::Off
    );
    assert_eq!(
        resolve_harness_auto_mirror_mode("antigravity", Some(&json!({ "autoMirror": true }))),
        AutoMirrorMode::SameHarness
    );
    assert_eq!(
        resolve_harness_auto_mirror_mode("antigravity", Some(&json!({ "autoMirror": false }))),
        AutoMirrorMode::Off
    );
    assert_eq!(
        resolve_harness_auto_mirror_mode(
            "antigravity",
            Some(&json!({ "autoMirrorMode": "cross-agent" }))
        ),
        AutoMirrorMode::SameHarness,
        "cross-agent on non-cross-agent harness must clamp to same-harness"
    );
    assert_eq!(
        resolve_harness_auto_mirror_mode(
            "claude-code",
            Some(&json!({ "autoMirrorMode": "same-harness", "autoMirror": true }))
        ),
        AutoMirrorMode::SameHarness,
        "explicit autoMirrorMode takes precedence over legacy autoMirror bool"
    );

    // 3. Persistence, clamping, engine cross-agent gate & Antigravity watcher guard
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(home.join(".claude").join("projects")).unwrap();
    // Deliberately do NOT create `.gemini/antigravity` to verify watcher stays inactive without AG!
    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-mode-matrix"), Some("Mode Matrix Mac"))
        .await
        .expect("init_huma");

    // Default state: SameHarness active for native harnesses, CrossAgent OFF, AG watcher OFF
    assert!(engine.has_auto_mirror_enabled_harnesses());
    assert!(
        !engine.has_cross_agent_auto_mirror_enabled(),
        "default same-harness mode must NOT report cross-agent mirroring enabled"
    );
    assert!(
        !engine.has_antigravity_auto_mirror_or_records(),
        "LS watcher must stay inactive when Antigravity is neither installed nor has mirrored records"
    );

    // Persisting `cross-agent` on `antigravity` clamps safely to `same-harness`
    let clamped_ag =
        set_harness_auto_mirror_mode(&paths, "antigravity", AutoMirrorMode::CrossAgent)
            .expect("set ag mode");
    assert_eq!(
        clamped_ag["harnesses"]["antigravity"]["autoMirrorMode"],
        json!("same-harness")
    );
    assert_eq!(
        clamped_ag["harnesses"]["antigravity"]["autoMirror"],
        Value::Bool(true)
    );
    assert!(!engine.has_cross_agent_auto_mirror_enabled());

    // Persisting `same-harness` on handoff-only `claude-desktop` clamps to `off`
    let clamped_cd =
        set_harness_auto_mirror_mode(&paths, "claude-desktop", AutoMirrorMode::SameHarness)
            .expect("set claude-desktop mode");
    assert_eq!(
        clamped_cd["harnesses"]["claude-desktop"]["autoMirrorMode"],
        json!("off")
    );
    assert_eq!(
        clamped_cd["harnesses"]["claude-desktop"]["autoMirror"],
        Value::Bool(false)
    );

    // Explicit opt-in `cross-agent` on `claude-code` activates `has_cross_agent_auto_mirror_enabled`
    let opt_in = set_harness_auto_mirror_mode(&paths, "claude-code", AutoMirrorMode::CrossAgent)
        .expect("opt-in cross-agent");
    assert_eq!(
        opt_in["harnesses"]["claude-code"]["autoMirrorMode"],
        json!("cross-agent")
    );
    assert_eq!(
        opt_in["harnesses"]["claude-code"]["autoMirror"],
        Value::Bool(true)
    );
    assert!(engine.has_cross_agent_auto_mirror_enabled());
    assert!(list_auto_mirror_harness_modes(&paths)
        .iter()
        .any(|(s, m)| s == "claude-code" && *m == AutoMirrorMode::CrossAgent));

    // Switching back to `same-harness` disables `has_cross_agent_auto_mirror_enabled`
    set_harness_auto_mirror_mode(&paths, "claude-code", AutoMirrorMode::SameHarness)
        .expect("back to same-harness");
    assert!(!engine.has_cross_agent_auto_mirror_enabled());

    // Creating `.gemini/antigravity` activates Antigravity LS watcher when in default same-harness
    fs::create_dir_all(home.join(".gemini").join("antigravity")).unwrap();
    assert!(engine.has_antigravity_auto_mirror_or_records());
    set_harness_auto_mirror_mode(&paths, "antigravity", AutoMirrorMode::Off).unwrap();
    assert!(!engine.has_antigravity_auto_mirror_or_records());
}

#[tokio::test]
async fn auto_mirror_default_same_harness_syncs_remote_device_without_cross_agent_pollution() {
    use huma_core::ingest::{ingest_exported_session, IngestRequest, IngestTurn};
    use huma_core::model::{SnapshotKind, TurnRole, TurnStatus, TurnType};

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let project_dir = home.join("code").join("same-harness-default-app");
    fs::create_dir_all(&project_dir).unwrap();
    fs::create_dir_all(home.join(".claude").join("projects")).unwrap();
    fs::create_dir_all(home.join(".codex").join("sessions")).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = V2Engine::with_adapter_env(paths.clone(), AdapterEnv::with_home(&home));
    engine
        .init_huma(None, Some("dev-local-default"), Some("Local Default Mac"))
        .await
        .expect("init_huma");

    // 1. Verify fresh `detect_harnesses` defaults both detected native harnesses to `same-harness`
    let detected = engine.detect_harnesses().await;
    for slug in ["claude-code", "codex"] {
        let item = detected
            .harnesses
            .iter()
            .find(|h| h.harness == slug)
            .expect(slug);
        assert!(item.detected);
        assert!(item.auto_mirror);
        assert_eq!(item.auto_mirror_mode, AutoMirrorMode::SameHarness);
        assert!(item.supports_native_auto_mirror);
        assert!(item.supports_cross_agent_mirror);
        assert!(!item.pending_antigravity_restart);
    }
    assert!(!engine.has_cross_agent_auto_mirror_enabled());

    // 2. Seed 1 local Codex session + 1 remote Codex session + 1 remote Claude Code session
    write_sample_codex_rollout(
        &home,
        &project_dir,
        "c1111111-1111-4111-8111-111111111101",
        &[
            ("user", "Local Codex session on this Mac", "2026-12-06T09:00:01.000Z"),
            ("assistant", "Handled locally in Codex.", "2026-12-06T09:00:05.000Z"),
        ],
    );
    engine
        .ingest_sessions(IngestSessionsParams {
            all: true,
            ..Default::default()
        })
        .await
        .expect("ingest local codex");

    let remote_codex_cid = "c2222222-2222-4222-8222-222222222202";
    let remote_cc_cid = "c3333333-3333-4333-8333-333333333303";
    {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();
        for (harness, cid, prompt) in [
            (
                huma_core::ids::HarnessId::Codex,
                remote_codex_cid,
                "Remote Codex session from office Mac",
            ),
            (
                huma_core::ids::HarnessId::ClaudeCode,
                remote_cc_cid,
                "Remote Claude Code session from office Mac",
            ),
        ] {
            ingest_exported_session(
                &IngestRequest {
                    device_id: "dev-office-mac".to_string(),
                    harness,
                    conversation_id: Some(cid.to_string()),
                    title: prompt.to_string(),
                    created_at: "2026-12-06T09:05:00Z".to_string(),
                    updated_at: "2026-12-06T09:05:10Z".to_string(),
                    turns: vec![
                        IngestTurn {
                            step_index: Some(0),
                            role: TurnRole::User,
                            turn_type: TurnType::Message,
                            content: prompt.to_string(),
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: "2026-12-06T09:05:01Z".to_string(),
                            metadata: None,
                        },
                        IngestTurn {
                            step_index: Some(1),
                            role: TurnRole::Assistant,
                            turn_type: TurnType::Message,
                            content: format!("Reply for {prompt}"),
                            thinking: None,
                            tool_calls: Vec::new(),
                            model: None,
                            status: TurnStatus::Completed,
                            usage: None,
                            code_provenance: None,
                            created_at: "2026-12-06T09:05:05Z".to_string(),
                            metadata: None,
                        },
                    ],
                    artifacts: Vec::new(),
                    snapshot_kind: SnapshotKind::HeadLatest,
                    ..Default::default()
                },
                &db,
                cas.as_ref(),
                &clock,
                &dlp,
                &policy,
            )
            .unwrap();
            db.with_raw_connection(|conn| {
                conn.execute(
                    "DELETE FROM local_head_bindings WHERE source_conversation_id = ?1",
                    rusqlite::params![cid],
                )?;
                Ok(())
            })
            .unwrap();
        }
    }

    // 3. WITHOUT toggling any setting, default `same-harness` syncs ONLY remote same-harness sessions
    //    and writes ZERO cross-agent sessions!
    let rep_default = engine
        .run_auto_mirror_pass(None, DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("default same-harness pass");
    assert_eq!(rep_default.failed_count, 0);
    assert_eq!(rep_default.by_harness.get("claude-code").copied(), Some(1));
    assert_eq!(rep_default.by_harness.get("codex").copied(), Some(1));
    assert_eq!(rep_default.mirrored_count, 2);

    let cc_files = find_files_with_ext(&home.join(".claude").join("projects"), "jsonl");
    assert_eq!(
        cc_files.len(),
        1,
        "claude-code in default same-harness mode must ONLY contain its own remote Claude Code session"
    );
    let cc_content = fs::read_to_string(&cc_files[0]).unwrap();
    assert!(cc_content.contains("Remote Claude Code session from office Mac"));
    assert!(!cc_content.contains("Codex"));

    // 4. Opting `claude-code` into `cross-agent` NOW mirrors both Codex sessions (local + remote)!
    set_harness_auto_mirror_mode(&paths, "claude-code", AutoMirrorMode::CrossAgent)
        .expect("enable cross-agent on claude-code");
    assert!(engine.has_cross_agent_auto_mirror_enabled());
    let rep_cross = engine
        .run_auto_mirror_pass(Some("claude-code"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("cross-agent pass");
    assert_eq!(rep_cross.failed_count, 0);
    assert_eq!(rep_cross.mirrored_count, 2);
    assert_eq!(rep_cross.by_harness.get("claude-code").copied(), Some(2));
    assert_eq!(
        find_files_with_ext(&home.join(".claude").join("projects"), "jsonl").len(),
        3
    );

    // 5. Explicit `off` on `codex` stops even remote same-harness Codex syncing
    set_harness_auto_mirror_mode(&paths, "codex", AutoMirrorMode::Off).unwrap();
    let remote_codex_cid2 = "c4444444-4444-4444-8444-444444444404";
    {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();
        ingest_exported_session(
            &IngestRequest {
                device_id: "dev-office-mac".to_string(),
                harness: huma_core::ids::HarnessId::Codex,
                conversation_id: Some(remote_codex_cid2.to_string()),
                title: "Remote Codex After Off".to_string(),
                created_at: "2026-12-06T09:10:00Z".to_string(),
                updated_at: "2026-12-06T09:10:10Z".to_string(),
                turns: vec![IngestTurn {
                    step_index: Some(0),
                    role: TurnRole::User,
                    turn_type: TurnType::Message,
                    content: "Must not write when codex mode is off".to_string(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    model: None,
                    status: TurnStatus::Completed,
                    usage: None,
                    code_provenance: None,
                    created_at: "2026-12-06T09:10:01Z".to_string(),
                    metadata: None,
                }],
                artifacts: Vec::new(),
                snapshot_kind: SnapshotKind::HeadLatest,
                ..Default::default()
            },
            &db,
            cas.as_ref(),
            &clock,
            &dlp,
            &policy,
        )
        .unwrap();
        db.with_raw_connection(|conn| {
            conn.execute(
                "DELETE FROM local_head_bindings WHERE source_conversation_id = ?1",
                rusqlite::params![remote_codex_cid2],
            )?;
            Ok(())
        })
        .unwrap();
    }
    let rep_off = engine
        .run_auto_mirror_pass(Some("codex"), DEFAULT_AUTO_MIRROR_PER_CYCLE)
        .await
        .expect("off pass");
    assert_eq!(rep_off.mirrored_count, 0);
}

#[tokio::test]
async fn auto_mirror_live_progress_and_pending_antigravity_restart_lifecycle() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let ag_dir = home.join(".gemini").join("antigravity");
    fs::create_dir_all(ag_dir.join("conversations")).unwrap();

    let paths = HumaPaths::from_home(home.join(".huma"));
    let engine = Arc::new(V2Engine::with_adapter_env(
        paths.clone(),
        AdapterEnv::with_home(&home),
    ));
    engine
        .init_huma(None, Some("dev-ag-restart-local"), Some("AG Restart Local"))
        .await
        .expect("init_huma");

    // Seed 2 remote Antigravity binary sessions (NO explicit `set_harness_auto_mirror` needed — default `same-harness`!)
    {
        let (db, cas, clock) = engine.open_store().unwrap();
        let dlp = huma_core::dlp::DefaultDlpScanner::new();
        let policy = huma_core::traits::DlpPolicy::personal_e2ee_default();
        for idx in 1..=2usize {
            let cid = format!("d1111111-1111-4111-8111-11111111110{idx}");
            huma_core::ingest::ingest_exported_session(
                &huma_core::ingest::IngestRequest {
                    device_id: "remote-ag-restart-mac".to_string(),
                    harness: huma_core::ids::HarnessId::Antigravity,
                    conversation_id: Some(cid.clone()),
                    title: format!("Remote AG Restart Session #{idx}"),
                    created_at: format!("2026-12-06T10:0{idx}:00Z"),
                    updated_at: format!("2026-12-06T10:0{idx}:10Z"),
                    turns: Vec::new(),
                    artifacts: vec![huma_core::ingest::IngestArtifact {
                        relative_path: ".huma-native/antigravity/conversation.pb".to_string(),
                        artifact_kind: huma_core::model::ArtifactKind::NativeMirror,
                        bytes: format!("restart-pb-{idx}").into_bytes(),
                        mime_type: Some("application/octet-stream".to_string()),
                    }],
                    snapshot_kind: huma_core::model::SnapshotKind::HeadLatest,
                    ..Default::default()
                },
                &db,
                cas.as_ref(),
                &clock,
                &dlp,
                &policy,
            )
            .unwrap();
            db.with_raw_connection(|conn| {
                conn.execute(
                    "DELETE FROM local_head_bindings WHERE harness = 'antigravity' AND source_conversation_id = ?1",
                    rusqlite::params![cid],
                )?;
                Ok(())
            })
            .unwrap();
        }
    }

    // 1. Simulate Antigravity `language_server` running while mirroring 2 remote sessions
    let ls_running = Arc::new(AtomicBool::new(true));
    let ls_hook_flag = Arc::clone(&ls_running);
    engine.set_antigravity_ls_running_hook(Some(Arc::new(move || {
        ls_hook_flag.load(Ordering::SeqCst)
    })));

    let captured_progress =
        Arc::new(std::sync::Mutex::new(Vec::<AutoMirrorProgressEvent>::new()));
    let captured_cb = Arc::clone(&captured_progress);
    let rep = engine
        .run_auto_mirror_pass_with_progress(
            Some("antigravity"),
            DEFAULT_AUTO_MIRROR_PER_CYCLE,
            Some(Arc::new(move |ev: AutoMirrorProgressEvent| {
                captured_cb.lock().unwrap().push(ev);
            })),
        )
        .await
        .expect("default same-harness antigravity pass");

    assert_eq!(rep.mirrored_count, 2);
    assert!(
        rep.pending_antigravity_restart,
        "AutoMirrorRunReport must report pending_antigravity_restart=true when mirrored while LS runs"
    );
    assert!(engine.is_antigravity_proto_reconcile_pending());

    // Exact live progress sequence: active start -> 1/2 -> 2/2 -> active=false finish
    assert_eq!(
        captured_progress.lock().unwrap().clone(),
        vec![
            AutoMirrorProgressEvent {
                harness: "antigravity".to_string(),
                completed: 0,
                total: 2,
                mirrored: 0,
                active: true,
            },
            AutoMirrorProgressEvent {
                harness: "antigravity".to_string(),
                completed: 1,
                total: 2,
                mirrored: 1,
                active: true,
            },
            AutoMirrorProgressEvent {
                harness: "antigravity".to_string(),
                completed: 2,
                total: 2,
                mirrored: 2,
                active: true,
            },
            AutoMirrorProgressEvent {
                harness: "antigravity".to_string(),
                completed: 2,
                total: 2,
                mirrored: 2,
                active: false,
            },
        ]
    );

    // `detect_harnesses` surfaces `pendingAntigravityRestart: true` ONLY on `antigravity`
    let det_pending = engine.detect_harnesses().await;
    let ag_pending = det_pending
        .harnesses
        .iter()
        .find(|h| h.harness == "antigravity")
        .unwrap();
    assert!(ag_pending.pending_antigravity_restart);
    assert_eq!(ag_pending.auto_mirror_mode, AutoMirrorMode::SameHarness);
    assert!(ag_pending.supports_native_auto_mirror);
    assert!(!ag_pending.supports_cross_agent_mirror);
    assert!(det_pending
        .harnesses
        .iter()
        .filter(|h| h.harness != "antigravity")
        .all(|h| !h.pending_antigravity_restart));

    // 2. Start SyncService with reconciled callback; when LS exits, pending clears & callback fires
    let reconciled_hits = Arc::new(AtomicUsize::new(0));
    let reconciled_cb = Arc::clone(&reconciled_hits);
    let svc = Arc::new(
        SyncService::new(paths.clone(), Arc::clone(&engine))
            .with_ag_ls_watch_interval(Duration::from_millis(25)),
    );
    svc.set_auto_mirror_reconciled_callback(Arc::new(move || {
        reconciled_cb.fetch_add(1, Ordering::SeqCst);
    }));
    svc.start(Some(3600.0), Some(3600.0), None, Some(false))
        .await
        .expect("start sync service");
    tokio::time::sleep(Duration::from_millis(75)).await;
    assert!(
        engine.is_antigravity_proto_reconcile_pending(),
        "pending flag stays armed while LS is still running"
    );

    // User quits Antigravity -> LS exits
    ls_running.store(false, Ordering::SeqCst);
    for _ in 0..80 {
        if !engine.is_antigravity_proto_reconcile_pending()
            && reconciled_hits.load(Ordering::SeqCst) > 0
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    svc.stop(false).await.expect("stop sync service");

    assert!(
        !engine.is_antigravity_proto_reconcile_pending(),
        "LS exit must clear pending_antigravity_restart"
    );
    assert!(
        reconciled_hits.load(Ordering::SeqCst) >= 1,
        "LS exit reconciliation must fire reconciled callback for frontend refresh"
    );
    let det_cleared = engine.detect_harnesses().await;
    assert!(
        !det_cleared
            .harnesses
            .iter()
            .find(|h| h.harness == "antigravity")
            .unwrap()
            .pending_antigravity_restart
    );

    // 3. No false-positive restart prompt on idle reconcile ticks when LS restarts with intact proto
    ls_running.store(true, Ordering::SeqCst);
    let idle_rec = engine
        .reconcile_antigravity_mirrors(true)
        .expect("idle reconcile while LS running");
    assert!(idle_rec.language_server_running);
    assert!(
        !engine.is_antigravity_proto_reconcile_pending(),
        "idle reconcile with intact proto must NOT falsely re-arm pendingAntigravityRestart"
    );
}

// ---------------------------------------------------------------------------
// T3 Code (`t3code`) Desktop Backend Detection, Config, Watcher & Engine Tests
// ---------------------------------------------------------------------------

#[test]
fn t3code_detection_config_permissions_and_watcher_resolution() {
    // 1. Canonical spec & capability alignment
    assert!(VALID_HARNESSES.contains(&"t3code"));
    assert_eq!(compatible_same_harnesses("t3code"), &["t3code"]);
    assert!(!supports_cross_agent_mirror("t3code"));
    assert!(!supports_native_auto_mirror("t3code"));
    assert!(!requires_native_binary_mirror("t3code"));
    assert_eq!(
        clamp_auto_mirror_mode("t3code", AutoMirrorMode::CrossAgent),
        AutoMirrorMode::Off
    );
    assert_eq!(
        clamp_auto_mirror_mode("t3code", AutoMirrorMode::SameHarness),
        AutoMirrorMode::Off
    );

    let spec = HARNESS_DETECTORS
        .iter()
        .find(|s| s.id == "t3code")
        .expect("t3code detector spec");
    assert_eq!(spec.display_name, "T3 Code");
    assert!(spec.binaries.contains(&"t3"));
    assert!(spec.binaries.contains(&"t3code"));
    assert!(spec.macos_apps.contains(&"T3 Code.app"));
    assert!(spec.macos_apps.contains(&"T3 Code (Beta).app"));
    assert!(spec.env_paths.iter().any(|e| e.var == "T3CODE_HOME"));
    assert!(spec.env_paths.iter().any(|e| e.var == "T3CODE_STATE_DIR"));
    assert_eq!(spec.audit_rel_dirs, &[".t3/userdata", ".t3"]);

    // 2. Config persistence & clamping for handoff-only t3code
    let (tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);
    let enabled_res = set_harness_enabled(&paths, "t3code", false).expect("disable t3code");
    assert_eq!(enabled_res["harnesses"]["t3code"]["enabled"], false);
    let reenabled_res = set_harness_enabled(&paths, "t3code", true).expect("enable t3code");
    assert_eq!(reenabled_res["harnesses"]["t3code"]["enabled"], true);

    let clamped_mode =
        set_harness_auto_mirror_mode(&paths, "t3code", AutoMirrorMode::CrossAgent)
            .expect("clamp t3code mode");
    assert_eq!(clamped_mode["harnesses"]["t3code"]["autoMirrorMode"], "off");
    assert_eq!(clamped_mode["harnesses"]["t3code"]["autoMirror"], false);
    let clamped_bool = set_harness_auto_mirror(&paths, "t3code", true).expect("clamp t3code bool");
    assert_eq!(clamped_bool["harnesses"]["t3code"]["autoMirrorMode"], "off");
    assert_eq!(clamped_bool["harnesses"]["t3code"]["autoMirror"], false);
    assert_eq!(
        get_harness_auto_mirror_mode(&paths, "t3code"),
        AutoMirrorMode::Off
    );
    assert!(
        !list_auto_mirror_enabled_harnesses(&paths)
            .iter()
            .any(|h| h == "t3code")
    );

    // 3. Isolated detection across every signal: clean home, statev2.sqlite, state.sqlite,
    //    userdata dir, .t3/bin/t3, `t3` binary on PATH, `t3code` binary on PATH, and .app bundles
    let probe_t3 = |home: &std::path::Path| {
        detect_harnesses_in_home(&paths, home)
            .harnesses
            .into_iter()
            .find(|h| h.harness == "t3code")
            .expect("t3code item")
    };

    let clean_home = tmp.path().join("clean-home");
    fs::create_dir_all(&clean_home).unwrap();
    let clean_item = probe_t3(&clean_home);
    assert!(!clean_item.detected);
    assert_eq!(clean_item.display_name, "T3 Code");
    assert!(!clean_item.supports_cross_agent_mirror);
    assert!(!clean_item.supports_native_auto_mirror);
    assert_eq!(clean_item.auto_mirror_mode, AutoMirrorMode::Off);

    // statev2.sqlite takes priority
    let home_v2 = tmp.path().join("home-v2");
    fs::create_dir_all(home_v2.join(".t3/userdata")).unwrap();
    fs::write(home_v2.join(".t3/userdata/statev2.sqlite"), b"").unwrap();
    let v2_item = probe_t3(&home_v2);
    assert!(v2_item.detected);
    assert!(v2_item
        .data_dir
        .as_deref()
        .unwrap_or("")
        .ends_with("statev2.sqlite"));

    // Legacy state.sqlite
    let home_v1 = tmp.path().join("home-v1");
    fs::create_dir_all(home_v1.join(".t3/userdata")).unwrap();
    fs::write(home_v1.join(".t3/userdata/state.sqlite"), b"").unwrap();
    let v1_item = probe_t3(&home_v1);
    assert!(v1_item.detected);
    assert!(v1_item
        .data_dir
        .as_deref()
        .unwrap_or("")
        .ends_with("state.sqlite"));

    // .t3/bin/t3 fallback + permissions audit falls back from .t3/userdata to .t3
    let home_bin_rel = tmp.path().join("home-bin-rel");
    fs::create_dir_all(home_bin_rel.join(".t3/bin")).unwrap();
    fs::write(home_bin_rel.join(".t3/bin/t3"), b"#!/bin/sh\n").unwrap();
    assert!(probe_t3(&home_bin_rel).detected);
    let fallback_audit = audit_agent_directories_in_home(&paths, &home_bin_rel, &home_bin_rel);
    let t3_fallback_entry = fallback_audit
        .iter()
        .find(|e| e.id == "t3code")
        .expect("t3code audit fallback to .t3");
    assert!(t3_fallback_entry.path.ends_with(".t3"));
    assert_eq!(t3_fallback_entry.status, "readable");

    // `t3` executable binary on PATH (`~/.local/bin/t3`)
    let home_t3_path = tmp.path().join("home-t3-path");
    let t3_bin = home_t3_path.join(".local/bin/t3");
    fs::create_dir_all(t3_bin.parent().unwrap()).unwrap();
    fs::write(&t3_bin, b"#!/bin/sh\necho t3\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&t3_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(probe_t3(&home_t3_path).detected);

    // `T3 Code (Beta).app` bundle detection
    let home_beta_app = tmp.path().join("home-beta-app");
    fs::create_dir_all(home_beta_app.join("Applications/T3 Code (Beta).app")).unwrap();
    assert!(probe_t3(&home_beta_app).detected);

    // 4. Watcher directory resolution: SQLite file -> parent userdata dir, .app skipped, TCC blocked
    let docs_sqlite = home_v2.join("Documents/t3/statev2.sqlite");
    fs::create_dir_all(docs_sqlite.parent().unwrap()).unwrap();
    fs::write(&docs_sqlite, b"").unwrap();
    let app_bundle = home_v2.join("Applications/T3 Code.app");
    fs::create_dir_all(&app_bundle).unwrap();
    let root_sqlite = home_v2.join("statev2.sqlite");
    fs::write(&root_sqlite, b"").unwrap();

    let make_item = |harness: &str, data_dir: &std::path::Path| HarnessDetectionItem {
        harness: harness.to_string(),
        display_name: harness.to_string(),
        detected: true,
        enabled: true,
        data_dir: Some(data_dir.to_string_lossy().into_owned()),
        auto_mirror: false,
        auto_mirror_mode: AutoMirrorMode::Off,
        supports_cross_agent_mirror: false,
        supports_native_auto_mirror: false,
        pending_antigravity_restart: false,
        mirrored_sessions_count: 0,
    };

    let watch_dirs = resolve_tcc_safe_watch_dirs(
        &[
            make_item("t3code", &home_v2.join(".t3/userdata/statev2.sqlite")),
            make_item("t3code-dup", &home_v2.join(".t3/userdata")),
            make_item("t3code-app", &app_bundle),
            make_item("t3code-tcc", &docs_sqlite),
            make_item("t3code-home", &root_sqlite),
        ],
        &home_v2,
    );
    assert_eq!(
        watch_dirs,
        vec![home_v2.join(".t3/userdata")],
        "SQLite file resolves to parent userdata dir, deduplicates, skips .app, blocks TCC, and refuses to watch home_dir"
    );
}

#[tokio::test]
async fn t3code_engine_detect_ingest_checkout_handoff_and_shared_sqlite_cleanup_guard() {
    use huma_core::db::AutoMirrorRecord;
    use huma_core::ids::HarnessId;

    let (tmp, paths) = setup_temp_huma_home();
    let fake_home = tmp.path().join("home");
    let project_dir = tmp.path().join("repo-t3");
    let userdata_dir = fake_home.join(".t3/userdata");
    fs::create_dir_all(&project_dir).unwrap();
    fs::create_dir_all(&userdata_dir).unwrap();

    let statev2_path = userdata_dir.join("statev2.sqlite");
    let statev1_path = userdata_dir.join("state.sqlite");

    // Seed a realistic minimal T3 Code v2 SQLite projection DB
    {
        let conn = rusqlite::Connection::open(&statev2_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE projection_projects (
                project_id TEXT PRIMARY KEY,
                title TEXT,
                workspace_root TEXT,
                deleted_at TEXT
            );
            CREATE TABLE orchestration_v2_projection_threads (
                thread_id TEXT PRIMARY KEY,
                project_id TEXT,
                title TEXT,
                default_provider TEXT,
                active_provider_thread_id TEXT,
                created_at TEXT,
                updated_at TEXT,
                archived_at TEXT,
                deleted_at TEXT,
                payload_json TEXT
            );
            CREATE TABLE orchestration_v2_projection_messages (
                message_id TEXT PRIMARY KEY,
                thread_id TEXT,
                run_id TEXT,
                node_id TEXT,
                role TEXT,
                streaming INTEGER,
                created_at TEXT,
                updated_at TEXT,
                payload_json TEXT
            );",
        )
        .unwrap();

        let project_root = project_dir.to_string_lossy().into_owned();
        conn.execute(
            "INSERT INTO projection_projects (project_id, title, workspace_root, deleted_at)
             VALUES (?1, ?2, ?3, NULL)",
            rusqlite::params!["proj-t3-1", "Huma T3 Repo", &project_root],
        )
        .unwrap();

        let thread_payload = json!({
            "branch": "feat/t3code",
            "modelSelection": { "provider": "codex", "model": "gpt-5.4" },
            "createdBy": "user"
        })
        .to_string();
        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads
             (thread_id, project_id, title, default_provider, active_provider_thread_id, created_at, updated_at, archived_at, deleted_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, NULL, NULL, ?7)",
            rusqlite::params![
                "thread-t3-001",
                "proj-t3-1",
                "Wire T3 Code backend sync",
                "codex",
                "2026-12-07T06:00:00.000Z",
                "2026-12-07T06:05:00.000Z",
                &thread_payload,
            ],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO orchestration_v2_projection_messages
             (message_id, thread_id, run_id, node_id, role, streaming, created_at, updated_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8)",
            rusqlite::params![
                "msg-1",
                "thread-t3-001",
                "run-1",
                "node-1",
                "user",
                "2026-12-07T06:00:05.000Z",
                "2026-12-07T06:00:05.000Z",
                json!({ "text": "Help integrate T3 Code into Huma Desktop." }).to_string(),
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO orchestration_v2_projection_messages
             (message_id, thread_id, run_id, node_id, role, streaming, created_at, updated_at, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8)",
            rusqlite::params![
                "msg-2",
                "thread-t3-001",
                "run-1",
                "node-2",
                "assistant",
                "2026-12-07T06:01:00.000Z",
                "2026-12-07T06:01:00.000Z",
                json!({ "text": "Added read-only WAL-safe T3 Code detection and handoff restore." }).to_string(),
            ],
        )
        .unwrap();
    }

    // Also place a legacy state.sqlite marker to ensure cleanup NEVER deletes either shared DB
    fs::write(&statev1_path, b"legacy-t3-sqlite-sentinel").unwrap();
    let v2_bytes_before = fs::read(&statev2_path).unwrap();

    let env = AdapterEnv::with_home(&fake_home).with_macos(true);
    let engine = V2Engine::with_adapter_env(paths.clone(), env);
    engine
        .init_huma(None, Some("dev-t3code-test"), Some("T3 Test Mac"))
        .await
        .expect("init_huma");

    // 1. Engine harness detection returns all 34 session-backed agents and flags t3code as handoff-only
    let detected = engine.detect_harnesses().await;
    assert_eq!(detected.harnesses.len(), 34);
    let t3_det = detected
        .harnesses
        .iter()
        .find(|h| h.harness == "t3code")
        .expect("t3code detection item");
    assert!(t3_det.detected);
    assert_eq!(t3_det.display_name, "T3 Code");
    assert!(!t3_det.supports_cross_agent_mirror);
    assert!(!t3_det.supports_native_auto_mirror);
    assert_eq!(t3_det.auto_mirror_mode, AutoMirrorMode::Off);

    // 2. Ingest T3 Code session into V2 SQLite vault
    let ingest = engine
        .ingest_sessions(IngestSessionsParams {
            harness: Some("t3code".to_string()),
            all: true,
            ..Default::default()
        })
        .await
        .expect("ingest t3code");
    assert_eq!(ingest.created, 1, "expected 1 ingested t3code session");
    assert!(ingest.total_turns_added >= 2);

    // 3. List, detail, and heatmap queries recognize HarnessId::T3code
    let listed = engine
        .list_sessions(None, Some("t3code"), false, false)
        .await
        .expect("list t3code sessions");
    assert_eq!(listed.sessions.len(), 1);
    assert_eq!(listed.sessions[0]["meta"]["sourceHarness"], "t3code");
    let sid = listed.sessions[0]["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_string();
    let project_fp = listed.sessions[0]["projectFingerprint"]
        .as_str()
        .expect("projectFingerprint")
        .to_string();
    let session_slug = listed.sessions[0]["meta"]["slug"]
        .as_str()
        .expect("slug")
        .to_string();
    let detail = engine
        .get_session_detail(&project_fp, &session_slug, Some(&sid), None, None)
        .expect("get t3code detail");
    assert_eq!(detail.meta["sourceHarness"], "t3code");
    assert!(detail.turns.len() >= 2);

    let heatmap = engine
        .get_activity_heatmap(Some("t3code"), Some(30))
        .expect("t3code heatmap");
    assert_eq!(heatmap.harness.as_deref(), Some("t3code"));
    assert_eq!(heatmap.total_sessions, 1);
    assert!(heatmap.total_turns >= 2);

    // 4. Checkout targeting `t3code` produces portable Handoff output and NEVER mutates statev2.sqlite
    let handoff_out = tmp.path().join("t3-handoff-out");
    let checkout = engine
        .checkout_session(
            &sid,
            None,
            None,
            Some(&sid),
            None,
            None,
            Some("t3code"),
            None,
            false,
            false,
            Some(&handoff_out.to_string_lossy()),
        )
        .await
        .expect("checkout t3code handoff");
    assert_eq!(checkout["restore"]["harness"], "t3code");
    assert_eq!(checkout["restore"]["mode"], "handoff");
    let handoff_path = checkout["restore"]["handoffPath"]
        .as_str()
        .expect("handoffPath");
    assert!(std::path::Path::new(handoff_path).is_file());
    assert_eq!(
        fs::read(&statev2_path).unwrap(),
        v2_bytes_before,
        "handoff restore must never modify statev2.sqlite"
    );

    // 5. Shared SQLite DB cleanup guard: even if an auto_mirror_records row exists for `t3code`,
    //    `clear_harness_auto_mirrors("t3code")` MUST keep the record and NEVER delete statev2.sqlite
    //    or state.sqlite.
    {
        use std::str::FromStr;
        let (db, _, _) = engine.open_store().expect("open_store");
        let parsed_sid = huma_core::ids::SessionId::from_str(&sid).unwrap();
        let heads = db.list_heads(parsed_sid).unwrap();
        let head = &heads[0];
        assert_eq!(head.harness, HarnessId::T3code);
        db.upsert_auto_mirror_record(&AutoMirrorRecord {
            target_harness: "t3code".to_string(),
            source_head_id: head.head_id.as_str().to_string(),
            source_session_id: sid.clone(),
            source_snapshot_hash: head
                .head_snapshot_hash
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            target_conversation_id: "thread-t3-001".to_string(),
            target_file_mtime_ms: None,
            target_turn_count: 2,
            mirrored_at: "2026-12-07T06:06:00.000Z".to_string(),
        })
        .unwrap();
    }

    let clear_rep = engine
        .clear_harness_auto_mirrors("t3code")
        .await
        .expect("clear t3code mirrors");
    assert_eq!(clear_rep.harness, "t3code");
    assert_eq!(clear_rep.removed_count, 0);
    assert_eq!(clear_rep.kept_modified_count, 1);
    assert_eq!(clear_rep.freed_bytes, 0);
    assert!(
        statev2_path.is_file(),
        "clear_harness_auto_mirrors must NEVER delete shared statev2.sqlite"
    );
    assert_eq!(fs::read(&statev2_path).unwrap(), v2_bytes_before);
    assert_eq!(
        fs::read(&statev1_path).unwrap(),
        b"legacy-t3-sqlite-sentinel",
        "clear_harness_auto_mirrors must NEVER delete shared state.sqlite"
    );
}
