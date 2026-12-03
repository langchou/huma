use crate::cli::{
    compute_child_proxy_env, compute_gdrive_oauth_ready, format_cli_error,
    install_bundled_cli_atomic, resolve_default_gdrive_client_id, resolve_writable_cwd,
    resolve_writable_cwd_with_fallbacks, run_git_checked, strip_ansi_escapes, CliOutput,
    DEFAULT_NO_PROXY,
};
#[cfg(unix)]
use crate::cli::run_huma_json_with_env;
use crate::commands::{
    build_navigate_event, canonicalize_reveal_target, status_response_from_value,
    validate_external_http_url,
};
use crate::config::{
    apply_harness_overrides, clear_remote_credentials, detect_harnesses_in_home,
    detect_harnesses_with_context, has_remote_credentials, has_remote_encryption, load_config,
    load_credentials, load_desktop_prefs, persist_onboarding_completed, persist_onboarding_reset,
    read_resource_profile, save_credentials, save_desktop_prefs, set_harness_enabled, set_language,
    update_config, validate_resource_profile, write_json_atomic, CredentialsFile,
    HarnessProbeContext, StoredRemoteCredential, HARNESS_DETECTORS, VALID_HARNESSES,
};
use crate::daemon::{
    get_daemon_status_sync, macos_taskpolicy_launch_prefix, macos_taskpolicy_pid_args,
    parse_windows_tasklist_csv_contains_pid, windows_daemon_creation_flags,
    WINDOWS_BELOW_NORMAL_PRIORITY_CLASS, WINDOWS_CREATE_NO_WINDOW,
};
use crate::error::IpcError;
use crate::git::{
    build_git_pull_args, build_git_push_args, git_list_refs_sync, git_log_sync,
    parse_ahead_behind, parse_for_each_ref_checkpoints, parse_for_each_ref_local,
    parse_for_each_ref_remote, parse_git_log_output,
};
use crate::paths::{
    validate_cli_value, validate_git_ref_arg, validate_remote_name, validate_safe_segment,
    HumaPaths,
};
use crate::permissions::{
    audit_agent_directories_in_home, audit_directories_safe, build_permissions_status_report,
    is_protected_macos_folder, is_protected_or_symlink_to_protected, macos_fda_probe_paths,
    probe_fda_paths, should_auto_start_daemon,
};
use crate::tray::{
    compute_popover_position, extract_usable_tray_rect_physical, is_tray_sync_enabled,
    should_suppress_reopen_after_blur, POPOVER_BLUR_DEBOUNCE_MS, POPOVER_WINDOW_LABEL,
};
use crate::{decide_window_close_action, WindowCloseAction};
use crate::remotes::{
    build_mount_google_drive_command, build_remote_quota_args, build_remote_rotate_args,
    infer_provider_hint, list_remotes_sync, normalize_remote_url_for_provider,
    set_remote_quota_sync, upsert_remote, upsert_remote_sync, validate_and_normalize_quota_policy,
    UpsertRemoteParams,
};
#[cfg(unix)]
use crate::remotes::mount_google_drive_oauth;
use crate::sessions::{
    compare_turn_filenames, get_session_detail, get_status_repo_fast_sync, list_projects_sync,
    list_sessions, list_sessions_repo_fast_sync,
};
use crate::types::{
    ConfigPatch, DesktopPrefs, MountGoogleDriveOauthInput, NavigateEvent, PermissionGrantState,
    PermissionPane, RemoteQuotaPolicy, RemoteQuotaReport, RemoteRotatePolicy, RemoteRotateResult,
    UninstallExecuteResponse, UninstallOptions, UninstallPreviewResponse, UpdatePhase,
    UpsertRemoteInput, CLOUDFLARE_R2_SAFE_CAP_BYTES, GOOGLE_DRIVE_FREE_STORAGE_BYTES,
    GOOGLE_DRIVE_SAFE_CAP_BYTES,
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
use std::sync::LazyLock;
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
fn harness_detection_and_bundled_cli_install() {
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

    // Test atomic bundled CLI install with 0755 permissions
    let src_cli = tmp.path().join("huma-src");
    let dst_cli = tmp.path().join("bin").join("huma");
    fs::write(&src_cli, "#!/bin/sh\necho 0.3.0\n").unwrap();
    let res = install_bundled_cli_atomic(&src_cli, &dst_cli).expect("install bundled cli");
    assert!(res.installed);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&dst_cli).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
    }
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
// 6. Git ref/log parsers + real temporary Git repo integration test
// ---------------------------------------------------------------------------

#[test]
fn git_ref_and_log_parsers() {
    assert_eq!(parse_ahead_behind("[ahead 3, behind 2]"), (Some(3), Some(2)));
    assert_eq!(parse_ahead_behind("[ahead 1]"), (Some(1), None));
    assert_eq!(parse_ahead_behind("[behind 4]"), (None, Some(4)));
    assert_eq!(parse_ahead_behind("[gone]"), (None, None));
    assert_eq!(parse_ahead_behind(""), (None, None));

    let local_raw = "\x1e*\x1fmain\x1faaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\x1faaaaaaa\x1fInitial commit\x1f2026-12-02T10:00:00Z\x1forigin/main\x1f[ahead 2]\n\x1e \x1fdevice/mac/main\x1fbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\x1fbbbbbbb\x1fForked\x1f2026-12-02T11:00:00Z\x1f\x1f\n";
    let locals = parse_for_each_ref_local(local_raw);
    assert_eq!(locals.len(), 2);
    assert!(locals[0].is_current);
    assert_eq!(locals[0].ahead, Some(2));
    assert!(!locals[0].is_device_branch);
    assert!(locals[1].is_device_branch);

    let remote_raw = "\x1eorigin/HEAD\x1faaaa\x1faaaa\x1fsubj\x1f2026-12-02T10:00:00Z\n\x1eorigin/device/linux/main\x1fcccc\x1fcccc\x1fsync\x1f2026-12-02T12:00:00Z\n";
    let remotes = parse_for_each_ref_remote(remote_raw);
    assert_eq!(remotes.len(), 1);
    assert_eq!(remotes[0].remote, "origin");
    assert_eq!(remotes[0].name, "device/linux/main");
    assert!(remotes[0].is_device_branch);

    let cp_raw = "\x1echeckpoint/v1-beta\x1fdddddddddddddddddddddddddddddddddddddddd\x1feeee\x1feeee\x1fMilestone 1\x1f2026-12-02T13:00:00Z\n";
    let cps = parse_for_each_ref_checkpoints(cp_raw);
    assert_eq!(cps.len(), 1);
    assert_eq!(cps[0].name, "v1-beta");
    assert_eq!(cps[0].tag_name, "checkpoint/v1-beta");
    assert_eq!(cps[0].short_sha, "ddddddd");

    let log_raw = "\x1e1111111111111111111111111111111111111111\x1f1111111\x1f0000000000000000000000000000000000000000\x1fHEAD -> main, tag: checkpoint/snap-1\x1fhuma\x1fhuma@local\x1f2026-12-02T14:00:00Z\x1fSnapshot session\x1fHuma-Device: macbook\nHuma-Project: proj-alpha\x1f\n12\t3\tprojects/proj-alpha/sessions/fix-auth/turns/0001_mac_abc123.json\n4\t0\tprojects/proj-alpha/sessions/fix-auth/context.md\n";
    let entries = parse_git_log_output(log_raw);
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert_eq!(e.short_sha, "1111111");
    assert_eq!(e.branches, vec!["main"]);
    assert_eq!(e.checkpoints, vec!["snap-1"]);
    assert_eq!(e.trailers.get("Huma-Device").map(String::as_str), Some("macbook"));
    assert_eq!(e.projects_touched, vec!["proj-alpha"]);
    assert_eq!(e.sessions_touched, vec!["proj-alpha/fix-auth"]);
    assert_eq!(e.files_count, 2);
    assert_eq!(e.insertions, 16);
    assert_eq!(e.deletions, 3);
}

#[tokio::test]
async fn real_git_repo_refs_log_and_session_detail_with_commits() {
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    // Initialize real temporary git repo
    run_git_checked(&paths.repo_dir, &["init".to_string(), "-b".to_string(), "main".to_string()])
        .expect("git init");
    run_git_checked(&paths.repo_dir, &["config".to_string(), "user.name".to_string(), "huma".to_string()])
        .unwrap();
    run_git_checked(&paths.repo_dir, &["config".to_string(), "user.email".to_string(), "huma@local".to_string()])
        .unwrap();

    // Populate a realistic Huma project + session layout
    let proj_dir = paths.projects_dir.join("fp-demo");
    let sess_dir = proj_dir.join("sessions").join("auth-refactor");
    fs::create_dir_all(sess_dir.join("turns")).unwrap();
    fs::create_dir_all(sess_dir.join("artifacts")).unwrap();
    fs::create_dir_all(sess_dir.join("merges")).unwrap();

    fs::write(
        proj_dir.join("project.yaml"),
        "schemaVersion: 1\nfingerprint: fp-demo\nname: Demo Project\nkind: git\ncreatedAt: '2026-12-02T00:00:00Z'\nupdatedAt: '2026-12-02T00:00:00Z'\n",
    )
    .unwrap();
    fs::write(
        sess_dir.join("meta.yaml"),
        "schemaVersion: 1\nid: sess-1\nslug: auth-refactor\ntitle: Auth Refactor\nsourceHarness: claude-code\nsourceDevice: mac-01\ncreatedAt: '2026-12-02T00:00:00Z'\nupdatedAt: '2026-12-02T00:00:00Z'\n",
    )
    .unwrap();
    fs::write(
        sess_dir.join("turns").join("0001_mac01_abcdef.json"),
        serde_json::to_string_pretty(&json!({
            "schemaVersion": 1,
            "id": "abcdef12",
            "sequence": 1,
            "role": "user",
            "type": "message",
            "sourceHarness": "claude-code",
            "sourceDevice": "mac-01",
            "createdAt": "2026-12-02T00:00:01Z",
            "content": "Refactor OAuth token refresh"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(sess_dir.join("context.md"), "# Auth Refactor\nDetails here.\n").unwrap();
    fs::write(
        sess_dir.join("artifacts").join("trace.bin.huma-blob.json"),
        serde_json::to_string(&json!({
            "schemaVersion": 1,
            "type": "huma-blob-pointer",
            "sha256": "a".repeat(64),
            "sizeBytes": 2048000,
            "originalFilename": "trace.bin",
            "storageKey": "blobs/sha256/aa/..."
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        sess_dir.join("merges").join("merge-1.json"),
        serde_json::to_string(&json!({
            "schemaVersion": 1,
            "id": "m-1",
            "mergedAt": "2026-12-02T00:05:00Z",
            "baseCommit": "0000000",
            "oursBranch": "main",
            "oursCommit": "1111111",
            "theirsBranch": "device/linux/main",
            "theirsCommit": "2222222",
            "strategy": "structural",
            "conflictsResolved": [],
            "summary": "Auto-merged turns"
        }))
        .unwrap(),
    )
    .unwrap();

    run_git_checked(&paths.repo_dir, &["add".to_string(), ".".to_string()]).unwrap();
    run_git_checked(
        &paths.repo_dir,
        &[
            "commit".to_string(),
            "-m".to_string(),
            "huma: snapshot auth-refactor\n\nHuma-Device: mac-01".to_string(),
        ],
    )
    .unwrap();
    run_git_checked(
        &paths.repo_dir,
        &[
            "tag".to_string(),
            "-a".to_string(),
            "checkpoint/before-deploy".to_string(),
            "-m".to_string(),
            "Before deploy".to_string(),
        ],
    )
    .unwrap();

    // Verify refs
    let refs = git_list_refs_sync(&paths).expect("list refs");
    assert_eq!(refs.head_branch.as_deref(), Some("main"));
    assert!(refs.is_clean);
    assert_eq!(refs.local_branches.len(), 1);
    assert_eq!(refs.checkpoints.len(), 1);
    assert_eq!(refs.checkpoints[0].name, "before-deploy");

    // Verify log
    let log = git_log_sync(&paths, 20, 0, true, None, None, None).expect("git log");
    assert_eq!(log.entries.len(), 1);
    assert!(!log.has_more);
    assert_eq!(log.entries[0].projects_touched, vec!["fp-demo"]);
    assert_eq!(log.entries[0].sessions_touched, vec!["fp-demo/auth-refactor"]);

    // Verify projects list
    let projects = list_projects_sync(&paths);
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].session_count, 1);

    // Verify get_session_detail (worktree + per-session commits!)
    let detail = get_session_detail(
        &paths,
        "fp-demo".to_string(),
        "auth-refactor".to_string(),
        None,
    )
    .await
    .expect("session detail");
    assert_eq!(detail.meta["title"], "Auth Refactor");
    assert_eq!(detail.turns.len(), 1);
    assert_eq!(detail.artifacts.len(), 1);
    assert!(detail.artifacts[0].is_blob_pointer);
    assert_eq!(detail.artifacts[0].relative_name, "trace.bin");
    assert_eq!(detail.artifacts[0].size_bytes, 2048000);
    assert_eq!(detail.merges.len(), 1);
    assert_eq!(detail.commits.len(), 1);
    assert!(detail.commits[0].subject.contains("auth-refactor"));

    // Verify get_session_detail at explicit git ref
    let at_ref = get_session_detail(
        &paths,
        "fp-demo".to_string(),
        "auth-refactor".to_string(),
        Some("checkpoint/before-deploy".to_string()),
    )
    .await
    .expect("session detail at ref");
    assert_eq!(at_ref.turns.len(), 1);
    assert_eq!(at_ref.artifacts[0].size_bytes, 2048000);
}

// ---------------------------------------------------------------------------
// 7. Updater state transitions, speed tracker, URL/path safety & remote presets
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

    // Stale PID cleanup
    let (_tmp, paths) = setup_temp_huma_home();
    fs::write(&paths.daemon_pid_path, "999999999\n").unwrap();
    write_json_atomic(
        &paths.daemon_state_path,
        &json!({ "status": "running", "pid": 999999999, "phase": "watching", "paused": false }),
        0o644,
    )
    .unwrap();
    let st = get_daemon_status_sync(&paths);
    assert!(!st.running);
    assert!(st.stale_pid_cleaned);
    assert!(!paths.daemon_pid_path.exists());
    assert_eq!(
        st.state.as_ref().and_then(|s| s.get("status")).and_then(Value::as_str),
        Some("stopped")
    );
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
    assert_eq!(local_remote.kind, "git");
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

#[test]
fn git_pull_and_push_resolve_default_remote_when_branch_given_without_remote() {
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);
    update_config(
        &paths,
        &ConfigPatch {
            default_remote: Some(Some("r2-backup".to_string())),
            ..Default::default()
        },
    )
    .expect("set defaultRemote");

    let pull_args = build_git_pull_args(&paths, None, Some("dev"), Some(false)).expect("pull args");
    assert_eq!(pull_args, vec!["pull", "r2-backup", "dev", "--no-auto-merge"]);

    let push_args =
        build_git_push_args(&paths, None, Some("dev"), true, Some(false)).expect("push args");
    assert_eq!(
        push_args,
        vec!["push", "r2-backup", "dev", "--force", "--no-fork"]
    );

    // Without defaultRemote, falls back to "origin"
    update_config(
        &paths,
        &ConfigPatch {
            default_remote: Some(None),
            ..Default::default()
        },
    )
    .expect("clear defaultRemote");
    let fallback_pull = build_git_pull_args(&paths, None, Some("feature/x"), None).unwrap();
    assert_eq!(fallback_pull, vec!["pull", "origin", "feature/x"]);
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
async fn local_folder_remote_refuses_bare_init_on_non_empty_dir() {
    let (tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);
    fs::create_dir_all(paths.repo_dir.join(".git")).unwrap();
    let non_empty_dir = tmp.path().join("existing-files");
    fs::create_dir_all(&non_empty_dir).unwrap();
    fs::write(non_empty_dir.join("notes.txt"), "do not pollute").unwrap();

    let err = upsert_remote(
        &paths,
        None,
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
    .expect_err("non-empty directory must refuse git init --bare");

    assert_eq!(err.code, "INVALID_INPUT");
    assert!(!non_empty_dir.join("HEAD").exists());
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
        "non-existent agent directories should be omitted to keep 33-agent audit clean"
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
fn remote_quota_and_rotate_cli_args_and_json_contract_round_trip() {
    assert_eq!(
        build_remote_quota_args(None).unwrap(),
        vec!["remote", "quota"]
    );
    assert_eq!(
        build_remote_quota_args(Some("r2-main")).unwrap(),
        vec!["remote", "quota", "r2-main"]
    );
    assert!(build_remote_quota_args(Some("--upload-pack=id")).is_err());

    assert_eq!(
        build_remote_rotate_args(
            Some("origin"),
            Some(true),
            Some(true),
            Some(true),
            Some(true),
            Some(30),
            Some(3),
            Some(75),
        )
        .unwrap(),
        vec![
            "remote",
            "rotate",
            "origin",
            "--dry-run",
            "--compact-bundles",
            "--prune-orphans",
            "--evict-oldest-blobs",
            "--max-age-days",
            "30",
            "--keep-bundles",
            "3",
            "--target-percent",
            "75",
        ]
    );
    // P0 #2: Explicit Some(false) MUST emit --no-* flags; None MUST omit flags!
    assert_eq!(
        build_remote_rotate_args(
            Some("origin"),
            Some(false),
            Some(false),
            Some(false),
            Some(false),
            None,
            None,
            None,
        )
        .unwrap(),
        vec![
            "remote",
            "rotate",
            "origin",
            "--no-compact-bundles",
            "--no-prune-orphans",
            "--no-evict-oldest-blobs",
        ]
    );
    assert_eq!(
        build_remote_rotate_args(None, None, None, None, None, None, None, None).unwrap(),
        vec!["remote", "rotate"]
    );
    assert!(build_remote_rotate_args(Some("-origin"), None, None, None, None, None, None, None).is_err());
    assert!(build_remote_rotate_args(None, None, None, None, None, Some(0), None, None).is_err());
    assert!(build_remote_rotate_args(None, None, None, None, None, None, Some(51), None).is_err());
    assert!(build_remote_rotate_args(None, None, None, None, None, None, None, Some(10)).is_err());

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
// 10. Child Process CWD, Proxy Propagation, ANSI Stripping & 33-Agent Magpie Parity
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
    let plain = "All 33 agents synced cleanly (0 errors).";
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
fn resolve_writable_cwd_creates_huma_home_and_never_returns_root() {
    let tmp = TempDir::new().unwrap();
    let new_huma_home = tmp.path().join("fresh-huma-home");
    assert!(!new_huma_home.exists());

    // Normal writable huma_home: created on demand and selected
    let paths = HumaPaths::from_home(new_huma_home.clone());
    let resolved = resolve_writable_cwd(&paths);
    assert_eq!(resolved, new_huma_home);
    assert!(new_huma_home.is_dir());
    assert_ne!(resolved, std::path::Path::new("/"));

    // Root "/" huma_home MUST fall back to user_home, NEVER "/"
    let fake_home = tmp.path().join("user-home");
    let fake_tmp = tmp.path().join("tmp-dir");
    fs::create_dir_all(&fake_home).unwrap();
    fs::create_dir_all(&fake_tmp).unwrap();

    let from_root = resolve_writable_cwd_with_fallbacks(
        std::path::Path::new("/"),
        Some(&fake_home),
        &fake_tmp,
    );
    assert_eq!(from_root, fake_home);
    assert_ne!(from_root, std::path::Path::new("/"));

    // When both huma_home and user_home are "/" or invalid, fall back to temp_dir, NEVER "/"
    let from_double_root = resolve_writable_cwd_with_fallbacks(
        std::path::Path::new("/"),
        Some(std::path::Path::new("/")),
        &fake_tmp,
    );
    assert_eq!(from_double_root, fake_tmp);
    assert_ne!(from_double_root, std::path::Path::new("/"));

    // Even public resolve_writable_cwd with "/" NEVER returns "/"
    let root_paths = HumaPaths::from_home(std::path::PathBuf::from("/"));
    let safe_cwd = resolve_writable_cwd(&root_paths);
    assert_ne!(safe_cwd, std::path::Path::new("/"));
    assert!(safe_cwd.is_dir());

    // Non-root Unix: read-only huma_home falls back to user_home
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid()` is always safe to call.
        if unsafe { libc::geteuid() } != 0 {
            let ro_dir = tmp.path().join("readonly-home");
            fs::create_dir_all(&ro_dir).unwrap();
            fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
            let ro_resolved =
                resolve_writable_cwd_with_fallbacks(&ro_dir, Some(&fake_home), &fake_tmp);
            let _ = fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755));
            assert_eq!(ro_resolved, fake_home);
        }
    }
}

#[test]
fn child_proxy_env_injection_and_macos_scutil_proxy_parser() {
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

    // 2. No existing proxy env -> config.update.proxy wins over system proxy
    let injected_cfg = compute_child_proxy_env(
        &[],
        Some("http://127.0.0.1:8888"),
        Some("http://127.0.0.1:7890"),
    );
    let map_cfg: HashMap<String, String> = injected_cfg.into_iter().collect();
    assert_eq!(map_cfg.get("HTTP_PROXY").map(String::as_str), Some("http://127.0.0.1:8888"));
    assert_eq!(map_cfg.get("HTTPS_PROXY").map(String::as_str), Some("http://127.0.0.1:8888"));
    assert_eq!(map_cfg.get("http_proxy").map(String::as_str), Some("http://127.0.0.1:8888"));
    assert_eq!(map_cfg.get("https_proxy").map(String::as_str), Some("http://127.0.0.1:8888"));
    assert_eq!(map_cfg.get("NO_PROXY").map(String::as_str), Some(DEFAULT_NO_PROXY));
    assert_eq!(map_cfg.get("no_proxy").map(String::as_str), Some(DEFAULT_NO_PROXY));

    // 3. No config proxy -> falls back to macOS system proxy (SOCKS injects ONLY ALL_PROXY/all_proxy)
    let injected_socks = compute_child_proxy_env(&[], None, Some("socks5h://127.0.0.1:1080"));
    let map_socks: HashMap<String, String> = injected_socks.into_iter().collect();
    assert!(!map_socks.contains_key("HTTP_PROXY"));
    assert!(!map_socks.contains_key("HTTPS_PROXY"));
    assert!(!map_socks.contains_key("http_proxy"));
    assert!(!map_socks.contains_key("https_proxy"));
    assert_eq!(
        map_socks.get("ALL_PROXY").map(String::as_str),
        Some("socks5h://127.0.0.1:1080")
    );
    assert_eq!(
        map_socks.get("all_proxy").map(String::as_str),
        Some("socks5h://127.0.0.1:1080")
    );
    assert_eq!(
        map_socks.get("NO_PROXY").map(String::as_str),
        Some(DEFAULT_NO_PROXY)
    );

    // 4. Existing NO_PROXY is preserved (case-insensitively for Windows compatibility)
    let existing_no_proxy = vec![("No_Proxy".to_string(), "corp.internal".to_string())];
    let injected_preserve_np =
        compute_child_proxy_env(&existing_no_proxy, None, Some("http://127.0.0.1:7890"));
    let map_np: HashMap<String, String> = injected_preserve_np.into_iter().collect();
    assert_eq!(map_np.get("HTTPS_PROXY").map(String::as_str), Some("http://127.0.0.1:7890"));
    assert!(!map_np.contains_key("NO_PROXY"));
    assert!(!map_np.contains_key("no_proxy"));

    // 5. Existing process proxy env MUST NOT be overwritten (including mixed-case Windows keys)
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "Https_Proxy",
        "HTTP_PROXY",
        "http_proxy",
        "Http_Proxy",
        "ALL_PROXY",
        "all_proxy",
        "All_Proxy",
    ] {
        let existing = vec![(key.to_string(), "http://10.0.0.1:3128".to_string())];
        let result = compute_child_proxy_env(
            &existing,
            Some("http://127.0.0.1:8888"),
            Some("http://127.0.0.1:7890"),
        );
        assert!(
            result.is_empty(),
            "existing {key} must suppress automatic proxy injection"
        );
    }

    // 6. Strict proxy URL sanitization: reject NUL, CR/LF, control chars, whitespace, disallowed schemes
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
        assert!(
            compute_child_proxy_env(&[], Some(bad), None).is_empty(),
            "compute_child_proxy_env must reject invalid config proxy: {bad:?}"
        );
    }
    // Invalid config_proxy falls back cleanly to valid system_proxy
    let fallback_map: HashMap<String, String> = compute_child_proxy_env(
        &[],
        Some("http://127.0.0.1:7890\0bad"),
        Some("http://127.0.0.1:7891"),
    )
    .into_iter()
    .collect();
    assert_eq!(
        fallback_map.get("HTTPS_PROXY").map(String::as_str),
        Some("http://127.0.0.1:7891")
    );

    // 7. IPv6 bare host bracketing and strict validation when scutil host contains "://"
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
fn magpie_33_agent_catalog_coverage_and_anti_false_positive_rules() {
    let expected_33: &[&str] = &[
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
    ];

    assert_eq!(HARNESS_DETECTORS.len(), 33);
    assert_eq!(VALID_HARNESSES.len(), 34);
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
    for slug in expected_33 {
        assert!(
            seen.contains(slug),
            "expected Magpie session-backed agent `{slug}` missing from HARNESS_DETECTORS"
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
    assert_eq!(clean_check.harnesses.len(), 33);
    for id in [
        "cursor",
        "qoder",
        "qoder-cn",
        "claude-code",
        "codex",
        "stepcode",
        "workbuddy",
        "workbuddy-ai",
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

    // Verify set_harness_enabled works for new Magpie agents
    let toggled = set_harness_enabled(&paths, "opencode", false).expect("toggle opencode");
    assert_eq!(toggled["harnesses"]["opencode"]["enabled"], false);
    let toggled_catpaw = set_harness_enabled(&paths, "catpaw", true).expect("toggle catpaw");
    assert_eq!(toggled_catpaw["harnesses"]["catpaw"]["enabled"], true);

    // Verify permissions audit includes huma + existing Magpie agents cleanly (omitting non-existent ones)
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
    assert!(!audit_ids.contains(&"kimi"));
    assert!(!audit_ids.contains(&"workbuddy"));
    assert!(!audit_ids.contains(&"claude-code")); // sign-in-only .credentials.json skipped!
    assert!(!audit_ids.contains(&"codex")); // sign-in-only auth.json skipped!
}

#[test]
fn popover_position_macos_windows_hidpi_and_multimonitor() {
    // 1. macOS top bar centered (1.0x)
    // tray center x = 1100 + 14 = 1114; pop_w = 368 -> x = 1114 - 184 = 930
    // y = tray_y(0) + tray_h(24) + gap(4) = 28
    assert_eq!(
        compute_popover_position(
            1100.0, 0.0, 28.0, 24.0, 368.0, 606.0, 0.0, 0.0, 1440.0, 900.0, 1.0, true
        ),
        (930, 28)
    );

    // 2. macOS right-edge clamping (1.0x): max_x = 1440 - 368 - 8 = 1064
    assert_eq!(
        compute_popover_position(
            1400.0, 0.0, 28.0, 24.0, 368.0, 606.0, 0.0, 0.0, 1440.0, 900.0, 1.0, true
        ),
        (1064, 28)
    );

    // 3. macOS left-edge clamping (1.0x): min_x = 0 + 8 = 8
    assert_eq!(
        compute_popover_position(
            12.0, 0.0, 28.0, 24.0, 368.0, 606.0, 0.0, 0.0, 1440.0, 900.0, 1.0, true
        ),
        (8, 28)
    );

    // 4. Windows bottom taskbar (1.0x): tray in bottom half -> place ABOVE tray
    // raw_x = 1750 + 16 - 184 = 1582 -> clamped to 1920 - 368 - 8 = 1544
    // raw_y = 1040 - 606 - 4 = 430 (within [8, 1080 - 606 - 8 = 466])
    assert_eq!(
        compute_popover_position(
            1750.0, 1040.0, 32.0, 40.0, 368.0, 606.0, 0.0, 0.0, 1920.0, 1080.0, 1.0, false
        ),
        (1544, 430)
    );

    // 5. Linux / non-macOS top bar (1.0x): tray in upper half -> place BELOW tray
    assert_eq!(
        compute_popover_position(
            1200.0, 0.0, 28.0, 28.0, 368.0, 606.0, 0.0, 0.0, 1920.0, 1080.0, 1.0, false
        ),
        (1030, 32)
    );

    // 6. HiDPI 2.0x scale factor (macOS Retina): margin = 16, gap = 8
    // Centered: raw_x = 2200 + 28 - 368 = 1860, y = 0 + 48 + 8 = 56
    assert_eq!(
        compute_popover_position(
            2200.0, 0.0, 56.0, 48.0, 736.0, 1212.0, 0.0, 0.0, 2880.0, 1800.0, 2.0, true
        ),
        (1860, 56)
    );
    // Right-edge clamp at 2.0x: max_x = 2880 - 736 - 16 = 2128
    assert_eq!(
        compute_popover_position(
            2810.0, 0.0, 56.0, 48.0, 736.0, 1212.0, 0.0, 0.0, 2880.0, 1800.0, 2.0, true
        ),
        (2128, 56)
    );
    // Left-edge clamp at 2.0x: min_x = 16
    assert_eq!(
        compute_popover_position(
            10.0, 0.0, 56.0, 48.0, 736.0, 1212.0, 0.0, 0.0, 2880.0, 1800.0, 2.0, true
        ),
        (16, 56)
    );

    // 7. Multi-monitor negative mon_x (secondary display left of primary)
    // mon_x = -1920, mon_w = 1920 -> right edge = 0 -> max_x = 0 - 368 - 8 = -376
    assert_eq!(
        compute_popover_position(
            -50.0, 0.0, 28.0, 24.0, 368.0, 606.0, -1920.0, 0.0, 1920.0, 1080.0, 1.0, true
        ),
        (-376, 28)
    );
    // Centered on negative-x monitor: raw_x = -960 + 14 - 184 = -1130
    assert_eq!(
        compute_popover_position(
            -960.0, 0.0, 28.0, 24.0, 368.0, 606.0, -1920.0, 0.0, 1920.0, 1080.0, 1.0, true
        ),
        (-1130, 28)
    );

    // 8. Multi-monitor positive offset (mon_x = 2880, mon_y = 120)
    // raw_x = 4600 + 14 - 184 = 4430, max_x = 2880 + 1920 - 368 - 8 = 4424 -> clamped to 4424
    // raw_y = 120 + 24 + 4 = 148
    assert_eq!(
        compute_popover_position(
            4600.0, 120.0, 28.0, 24.0, 368.0, 606.0, 2880.0, 120.0, 1920.0, 1080.0, 1.0, true
        ),
        (4424, 148)
    );

    // 9. Defensive edge cases: invalid scale & tiny monitor must never panic
    assert_eq!(
        compute_popover_position(
            50.0, 0.0, 20.0, 20.0, 368.0, 606.0, 0.0, 0.0, 300.0, 400.0, 0.0, true
        ),
        (8, 8)
    );
    assert_eq!(
        compute_popover_position(
            1100.0, 0.0, 28.0, 24.0, 368.0, 606.0, 0.0, 0.0, 1440.0, 900.0, f64::NAN, true
        ),
        (930, 28)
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
}

#[test]
fn gdrive_oauth_command_builder_enforces_env_only_secrets_and_validation() {
    // 1. Default folder & remote name, secrets strictly in env (NEVER argv)
    let spec = build_mount_google_drive_command(&MountGoogleDriveOauthInput {
        remote_name: None,
        folder: None,
        app_data: Some(false),
        client_id: Some("cid-123.apps.googleusercontent.com".to_string()),
        client_secret: Some("GOCSPX-top-secret".to_string()),
        relogin: Some(true),
        passphrase: Some("my-e2ee-passphrase".to_string()),
        apply_free_tier_cap: Some(true),
    })
    .expect("build default gdrive mount command");

    assert_eq!(spec.remote_name, "origin");
    assert_eq!(spec.folder, "HumaSync");
    assert_eq!(
        spec.args,
        vec![
            "remote",
            "mount-gdrive",
            "HumaSync",
            "--name",
            "origin",
            "--client-id",
            "cid-123.apps.googleusercontent.com",
            "--relogin",
            "--preset",
            "gdrive-free",
        ]
    );
    assert!(
        !spec.args.iter().any(|a| a.contains("GOCSPX-top-secret")),
        "client_secret MUST NEVER appear in CLI argv"
    );
    assert!(
        !spec.args.iter().any(|a| a.contains("my-e2ee-passphrase")),
        "passphrase MUST NEVER appear in CLI argv"
    );
    assert_eq!(
        spec.env,
        vec![
            (
                "HUMA_GDRIVE_CLIENT_SECRET".to_string(),
                "GOCSPX-top-secret".to_string()
            ),
            (
                "HUMA_REMOTE_PASSPHRASE".to_string(),
                "my-e2ee-passphrase".to_string()
            ),
        ]
    );

    // 2. appDataFolder mode omits positional folder and passes --app-data
    let app_data_spec = build_mount_google_drive_command(&MountGoogleDriveOauthInput {
        remote_name: Some("backup".to_string()),
        folder: None,
        app_data: Some(true),
        ..Default::default()
    })
    .expect("build appDataFolder command");
    assert_eq!(app_data_spec.remote_name, "backup");
    assert_eq!(app_data_spec.folder, "appDataFolder");
    assert_eq!(
        app_data_spec.args,
        vec!["remote", "mount-gdrive", "--name", "backup", "--app-data"]
    );
    assert!(app_data_spec.env.is_empty());

    // 3. Reject control chars / flag injection in remote_name, folder, client_id, client_secret, passphrase
    for bad in [
        MountGoogleDriveOauthInput {
            remote_name: Some("--evil".to_string()),
            ..Default::default()
        },
        MountGoogleDriveOauthInput {
            folder: Some("HumaSync/../escape".to_string()),
            ..Default::default()
        },
        MountGoogleDriveOauthInput {
            folder: Some("HumaSync\n".to_string()),
            ..Default::default()
        },
        MountGoogleDriveOauthInput {
            client_id: Some("--flag".to_string()),
            ..Default::default()
        },
        MountGoogleDriveOauthInput {
            client_id: Some("cid\nnewline".to_string()),
            ..Default::default()
        },
        MountGoogleDriveOauthInput {
            client_secret: Some("sec\r\n".to_string()),
            ..Default::default()
        },
        MountGoogleDriveOauthInput {
            client_secret: Some("sec\0nul".to_string()),
            ..Default::default()
        },
        MountGoogleDriveOauthInput {
            passphrase: Some("pass\nword".to_string()),
            ..Default::default()
        },
    ] {
        let err = build_mount_google_drive_command(&bad)
            .expect_err("invalid mount_google_drive_oauth input MUST be rejected");
        assert_eq!(err.code, "INVALID_INPUT");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn mount_google_drive_oauth_passes_secrets_via_env_strips_ansi_and_enforces_timeout() {
    use std::os::unix::fs::PermissionsExt;

    let (tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    // Pre-register the gdrive remote in config.json (simulating what `huma remote mount-gdrive` writes)
    let _ = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "gdrive-oauth".to_string(),
            mode: "add".to_string(),
            provider: "gdrive".to_string(),
            url: "gdrive://HumaSync".to_string(),
            ..Default::default()
        },
    )
    .expect("seed gdrive remote");

    // Create a fake bundled CLI under resource_dir/bin/huma (100% isolated, no env var mutation)
    let res_dir = tmp.path().join("resources");
    let bin_dir = res_dir.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let argv_log = tmp.path().join("argv.log");
    let env_log = tmp.path().join("env.log");
    let fake_huma = bin_dir.join("huma");

    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$@" > "{argv}"
printf 'SECRET=%s\nPASS=%s\n' "$HUMA_GDRIVE_CLIENT_SECRET" "$HUMA_REMOTE_PASSPHRASE" > "{env}"
printf '{{"folder":"HumaSync","accountEmail":"tester@gmail.com","authenticatedViaBrowser":true,"message":"\\u001b[32mMounted Google Drive\\u001b[0m"}}\n'
"#,
        argv = argv_log.display(),
        env = env_log.display()
    );
    fs::write(&fake_huma, script).unwrap();
    fs::set_permissions(&fake_huma, fs::Permissions::from_mode(0o755)).unwrap();

    let resp = mount_google_drive_oauth(
        &paths,
        Some(res_dir.clone()),
        MountGoogleDriveOauthInput {
            remote_name: Some("gdrive-oauth".to_string()),
            folder: Some("HumaSync".to_string()),
            app_data: Some(false),
            client_id: Some("cid-test.apps.googleusercontent.com".to_string()),
            client_secret: Some("GOCSPX-env-only-secret".to_string()),
            relogin: Some(false),
            passphrase: Some("env-only-passphrase".to_string()),
            apply_free_tier_cap: Some(true),
        },
    )
    .await
    .expect("mount_google_drive_oauth succeeds");

    assert_eq!(resp.remote.name, "gdrive-oauth");
    assert_eq!(resp.remote.kind, "gdrive");
    assert_eq!(resp.remote.provider_hint, "gdrive");
    assert!(resp.remote.has_encryption_passphrase);
    assert_eq!(
        resp.remote.quota.as_ref().and_then(|q| q.preset.as_deref()),
        Some("gdrive-free")
    );
    assert_eq!(resp.folder, "HumaSync");
    assert_eq!(resp.account_email.as_deref(), Some("tester@gmail.com"));
    assert!(resp.authenticated_via_browser);
    assert_eq!(resp.message, "Mounted Google Drive");
    assert!(!resp.message.contains('\x1b'));

    // Verify argv NEVER contained either secret, while child env received BOTH!
    let logged_argv = fs::read_to_string(&argv_log).expect("read argv log");
    assert!(!logged_argv.contains("GOCSPX-env-only-secret"));
    assert!(!logged_argv.contains("env-only-passphrase"));
    assert!(logged_argv.contains("mount-gdrive"));
    assert!(logged_argv.contains("--preset"));
    assert!(logged_argv.contains("gdrive-free"));

    let logged_env = fs::read_to_string(&env_log).expect("read env log");
    assert!(logged_env.contains("SECRET=GOCSPX-env-only-secret"));
    assert!(logged_env.contains("PASS=env-only-passphrase"));

    // Verify run_huma_json_with_env enforces timeout cleanly without hanging
    let slow_res = tmp.path().join("slow-resources");
    let slow_bin_dir = slow_res.join("bin");
    fs::create_dir_all(&slow_bin_dir).unwrap();
    let slow_huma = slow_bin_dir.join("huma");
    fs::write(&slow_huma, "#!/bin/sh\nsleep 10\n").unwrap();
    fs::set_permissions(&slow_huma, fs::Permissions::from_mode(0o755)).unwrap();

    let timeout_err = run_huma_json_with_env(
        paths.clone(),
        Some(slow_res),
        vec!["remote".to_string(), "mount-gdrive".to_string()],
        vec![],
        Duration::from_millis(150),
    )
    .await
    .expect_err("slow CLI must time out");
    assert_eq!(timeout_err.code, "CLI_TIMEOUT");
}

// ---------------------------------------------------------------------------
// 11. v0.3.4 — Sub-20ms Pure-Rust Repo Reader, Resource Profile QoS & Zero-Form Google Drive
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_sessions_and_get_status_repo_fast_sync_read_metadata_counts_and_filters() {
    let (_tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    // Initialize a real git repo in paths.repo_dir so `.git/HEAD` resolves cleanly
    run_git_checked(&paths.repo_dir, &["init".to_string(), "-b".to_string(), "main".to_string()])
        .expect("git init");
    run_git_checked(
        &paths.repo_dir,
        &[
            "config".to_string(),
            "user.email".to_string(),
            "test@huma.local".to_string(),
        ],
    )
    .expect("git config email");
    run_git_checked(
        &paths.repo_dir,
        &[
            "config".to_string(),
            "user.name".to_string(),
            "Huma Test".to_string(),
        ],
    )
    .expect("git config name");

    // Device paths mapping
    write_json_atomic(
        &paths.device_paths_path,
        &json!({
            "projects": {
                "fp-alpha": { "paths": ["/Users/dev/alpha"] },
                "fp-beta": { "paths": ["/Users/dev/beta"] }
            }
        }),
        0o644,
    )
    .unwrap();

    // Project 1: fp-alpha (2 sessions: claude-code & codex + 1 empty stray dir ignored)
    let proj_alpha = paths.projects_dir.join("fp-alpha");
    fs::create_dir_all(proj_alpha.join("sessions").join("stray-empty")).unwrap();
    fs::write(
        proj_alpha.join("project.yaml"),
        "schemaVersion: 1\nfingerprint: fp-alpha\nname: Alpha App\nkind: git\ncreatedAt: '2026-12-01T00:00:00Z'\nupdatedAt: '2026-12-02T00:00:00Z'\n",
    )
    .unwrap();

    // Session A (newest): 3 turns where turn 0001 is intentionally corrupt JSON to PROVE fast-path
    // only parses the single last sorted `.json` file! Plus nested artifacts & 2 merges (json + yaml).
    let sess_a = proj_alpha.join("sessions").join("claude-feat");
    fs::create_dir_all(sess_a.join("turns")).unwrap();
    fs::create_dir_all(sess_a.join("artifacts").join("nested")).unwrap();
    fs::create_dir_all(sess_a.join("merges")).unwrap();
    fs::write(
        sess_a.join("meta.yaml"),
        "schemaVersion: 1\nid: s-a\nslug: claude-feat\ntitle: Claude Feature\nsourceHarness: claude-code\nsourceDevice: dev-mac-01\ntags: []\ncreatedAt: '2026-12-01T10:00:00Z'\nupdatedAt: '2026-12-03T12:00:00Z'\n",
    )
    .unwrap();
    fs::write(sess_a.join("turns").join("0001_mac_aaa.json"), "{corrupt-not-read").unwrap();
    fs::write(sess_a.join("turns").join("0002_mac_bbb.json"), "{also-corrupt-not-read").unwrap();
    fs::write(
        sess_a.join("turns").join("0003_mac_ccc.json"),
        serde_json::to_string(&json!({
            "id": "t3",
            "sequence": 3,
            "createdAt": "2026-12-03T11:59:59Z",
            "content": "Final turn"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(sess_a.join("turns").join("notes.txt"), "ignored non-json").unwrap();
    fs::write(sess_a.join("artifacts").join("top.md"), "artifact 1").unwrap();
    fs::write(
        sess_a.join("artifacts").join("nested").join("deep.bin.huma-blob.json"),
        "{}",
    )
    .unwrap();
    fs::write(sess_a.join("merges").join("m1.json"), "{}").unwrap();
    fs::write(sess_a.join("merges").join("m2.yaml"), "id: m2\n").unwrap();
    fs::write(sess_a.join("merges").join("README.txt"), "ignored").unwrap();

    // Session B (middle): last sorted turn is corrupt -> must fall back cleanly to meta.updatedAt!
    let sess_b = proj_alpha.join("sessions").join("codex-fix");
    fs::create_dir_all(sess_b.join("turns")).unwrap();
    fs::write(
        sess_b.join("meta.yaml"),
        "schemaVersion: 1\nid: s-b\nslug: codex-fix\ntitle: Codex Fix\nsourceHarness: codex\nsourceDevice: dev-mac-01\ntags: []\ncreatedAt: '2026-12-01T08:00:00Z'\nupdatedAt: '2026-12-02T09:30:00Z'\n",
    )
    .unwrap();
    fs::write(sess_b.join("turns").join("0001_mac_zzz.json"), "not valid json").unwrap();

    // Project 2: fp-beta (1 session with 0 turns, 0 artifacts, 0 merges)
    let proj_beta = paths.projects_dir.join("fp-beta");
    let sess_c = proj_beta.join("sessions").join("agy-empty");
    fs::create_dir_all(&sess_c).unwrap();
    fs::write(
        proj_beta.join("project.yaml"),
        "schemaVersion: 1\nfingerprint: fp-beta\nname: Beta Lib\nkind: directory\ncreatedAt: '2026-12-01T00:00:00Z'\nupdatedAt: '2026-12-01T01:00:00Z'\n",
    )
    .unwrap();
    fs::write(
        sess_c.join("meta.yaml"),
        "schemaVersion: 1\nid: s-c\nslug: agy-empty\ntitle: Empty Session\nsourceHarness: antigravity\nsourceDevice: dev-mac-01\ntags: []\ncreatedAt: '2026-12-01T01:00:00Z'\nupdatedAt: '2026-12-01T02:00:00Z'\n",
    )
    .unwrap();

    run_git_checked(&paths.repo_dir, &["add".to_string(), ".".to_string()]).unwrap();
    run_git_checked(
        &paths.repo_dir,
        &["commit".to_string(), "-m".to_string(), "seed fast reader test".to_string()],
    )
    .unwrap();
    let expected_head = run_git_checked(
        &paths.repo_dir,
        &["rev-parse".to_string(), "HEAD".to_string()],
    )
    .unwrap()
    .trim()
    .to_string();

    // 1. Full fast-path listing
    let all = list_sessions_repo_fast_sync(&paths, None, None).expect("fast list all");
    assert_eq!(all.projects.len(), 2);
    assert_eq!(all.projects[0].meta["fingerprint"], "fp-alpha");
    assert_eq!(all.projects[0].session_count, 2);
    assert_eq!(all.projects[0].local_paths, vec!["/Users/dev/alpha"]);
    assert_eq!(all.projects[1].meta["fingerprint"], "fp-beta");
    assert_eq!(all.projects[1].session_count, 1);
    assert!(all.live_sessions.is_empty());
    assert!(all.untracked_live_sessions.is_empty());

    // Sorted strictly by meta.updatedAt descending
    assert_eq!(all.sessions.len(), 3);
    assert_eq!(all.sessions[0]["projectFingerprint"], "fp-alpha");
    assert_eq!(all.sessions[0]["projectName"], "Alpha App");
    assert_eq!(all.sessions[0]["meta"]["slug"], "claude-feat");
    assert_eq!(all.sessions[0]["turnCount"], 3);
    assert_eq!(all.sessions[0]["artifactCount"], 2);
    assert_eq!(all.sessions[0]["mergeCount"], 2);
    assert_eq!(all.sessions[0]["lastTurnAt"], "2026-12-03T11:59:59Z");

    assert_eq!(all.sessions[1]["meta"]["slug"], "codex-fix");
    assert_eq!(all.sessions[1]["turnCount"], 1);
    assert_eq!(all.sessions[1]["lastTurnAt"], "2026-12-02T09:30:00Z"); // fallback to meta.updatedAt

    assert_eq!(all.sessions[2]["projectFingerprint"], "fp-beta");
    assert_eq!(all.sessions[2]["projectName"], "Beta Lib");
    assert_eq!(all.sessions[2]["meta"]["slug"], "agy-empty");
    assert_eq!(all.sessions[2]["turnCount"], 0);
    assert_eq!(all.sessions[2]["artifactCount"], 0);
    assert_eq!(all.sessions[2]["mergeCount"], 0);
    assert!(all.sessions[2]["lastTurnAt"].is_null());

    // 2. Project filter & harness filter
    let only_alpha = list_sessions_repo_fast_sync(&paths, Some("fp-alpha"), None).unwrap();
    assert_eq!(only_alpha.projects.len(), 2);
    assert_eq!(only_alpha.sessions.len(), 2);

    let only_codex = list_sessions_repo_fast_sync(&paths, None, Some("codex")).unwrap();
    assert_eq!(only_codex.sessions.len(), 1);
    assert_eq!(only_codex.sessions[0]["meta"]["slug"], "codex-fix");

    let combined = list_sessions_repo_fast_sync(&paths, Some("fp-beta"), Some("codex")).unwrap();
    assert!(combined.sessions.is_empty());

    // Reject path traversal / flag injection
    assert_eq!(
        list_sessions_repo_fast_sync(&paths, Some("../escape"), None)
            .expect_err("reject bad fp")
            .code,
        "INVALID_INPUT"
    );
    assert_eq!(
        list_sessions_repo_fast_sync(&paths, None, Some("--evil"))
            .expect_err("reject bad harness")
            .code,
        "INVALID_INPUT"
    );

    // 3. Async list_sessions with include_live == Some(false) uses pure-Rust fast-path (no CLI needed)
    let via_async = list_sessions(&paths, None, None, None, Some(false), None)
        .await
        .expect("async fast list_sessions");
    assert_eq!(via_async.sessions.len(), 3);
    assert_eq!(via_async.projects.len(), 2);

    // 4. get_status_repo_fast_sync matches HumaStatusReport + StatusResponse keys 100%
    let status_val = get_status_repo_fast_sync(&paths).expect("fast status");
    assert_eq!(status_val["initialized"], true);
    assert_eq!(status_val["deviceId"], "dev-mac-01");
    assert_eq!(status_val["deviceName"], "Jonty's Mac");
    assert_eq!(status_val["branch"], "main");
    assert_eq!(status_val["currentBranch"], "main");
    assert_eq!(status_val["defaultBranch"], "main");
    assert_eq!(status_val["defaultRemote"], "origin");
    assert_eq!(status_val["autoSync"], false);
    assert_eq!(status_val["headCommit"], expected_head);
    assert_eq!(status_val["headShortSha"], &expected_head[..7]);
    assert_eq!(status_val["totalProjects"], 2);
    assert_eq!(status_val["totalSessions"], 3);
    assert_eq!(status_val["projectsCount"], 2);
    assert_eq!(status_val["sessionsCount"], 3);
    assert_eq!(status_val["isClean"], true);
    assert_eq!(status_val["pending"]["totalFiles"], 0);
    assert_eq!(status_val["liveSessions"], json!([]));
    assert_eq!(status_val["untrackedLiveSessions"], json!([]));
    assert!(status_val["detectedHarnesses"].is_object());
    assert!(status_val["harnesses"].is_object());
    assert!(status_val["remotes"].is_object());

    let typed = status_response_from_value(&paths, &status_val);
    assert_eq!(typed.branch.as_deref(), Some("main"));
    assert_eq!(typed.head_commit.as_deref(), Some(expected_head.as_str()));
    assert_eq!(typed.head_short_sha.as_deref(), Some(&expected_head[..7]));
    assert_eq!(typed.total_projects, 2);
    assert_eq!(typed.total_sessions, 3);
    assert_eq!(typed.live_sessions_count, 0);

    // 5. Detached HEAD resolves headCommit cleanly with branch = null
    run_git_checked(
        &paths.repo_dir,
        &["checkout".to_string(), "--detach".to_string(), "HEAD".to_string()],
    )
    .unwrap();
    let detached = get_status_repo_fast_sync(&paths).expect("detached fast status");
    assert!(detached["branch"].is_null());
    assert!(detached["currentBranch"].is_null());
    assert_eq!(detached["headCommit"], expected_head);
    assert_eq!(detached["headShortSha"], &expected_head[..7]);

    // 6. Numeric turn filename comparison past 9,999 turns matches repository.ts
    assert!(compare_turn_filenames("10000_turn.json", "9999_turn.json").is_gt());
    assert!(compare_turn_filenames("0009_turn.json", "0010_turn.json").is_lt());
    assert!(compare_turn_filenames("0001_b.json", "0001_a.json").is_gt());

    let s1_turns = paths
        .projects_dir
        .join("fp-alpha/sessions/claude-feat/turns");
    fs::write(
        s1_turns.join("9999_turn.json"),
        r#"{"id":"t9999","createdAt":"2026-12-03T12:00:00Z"}"#,
    )
    .unwrap();
    fs::write(
        s1_turns.join("10000_turn.json"),
        r#"{"id":"t10000","createdAt":"2026-12-03T13:00:00Z"}"#,
    )
    .unwrap();
    let after_10k = list_sessions_repo_fast_sync(&paths, Some("fp-alpha"), None).unwrap();
    let claude_sess = after_10k
        .sessions
        .iter()
        .find(|s| s["meta"]["slug"] == "claude-feat")
        .expect("claude-feat session");
    assert_eq!(claude_sess["turnCount"], 5);
    assert_eq!(claude_sess["lastTurnAt"], "2026-12-03T13:00:00Z");
}

#[test]
fn resource_profile_config_validation_persistence_and_os_qos_flags() {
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

    // macOS taskpolicy launch prefix & PID QoS helpers
    assert_eq!(
        macos_taskpolicy_launch_prefix("eco"),
        Some(&["-c", "background", "-d", "throttle"][..])
    );
    assert_eq!(
        macos_taskpolicy_launch_prefix("balanced"),
        Some(&["-c", "utility", "-d", "throttle"][..])
    );
    assert_eq!(macos_taskpolicy_launch_prefix("fast"), None);

    assert_eq!(macos_taskpolicy_pid_args(0, "eco", false), None);
    assert_eq!(
        macos_taskpolicy_pid_args(4242, "eco", false),
        Some(vec!["-b".to_string(), "-p".to_string(), "4242".to_string()])
    );
    assert_eq!(
        macos_taskpolicy_pid_args(4242, "balanced", false),
        Some(vec![
            "-B".to_string(),
            "-t".to_string(),
            "3".to_string(),
            "-l".to_string(),
            "3".to_string(),
            "-p".to_string(),
            "4242".to_string()
        ])
    );
    assert_eq!(macos_taskpolicy_pid_args(4242, "fast", false), None);
    assert_eq!(
        macos_taskpolicy_pid_args(4242, "fast", true),
        Some(vec![
            "-B".to_string(),
            "-t".to_string(),
            "0".to_string(),
            "-l".to_string(),
            "0".to_string(),
            "-p".to_string(),
            "4242".to_string()
        ])
    );

    // Windows creation_flags: BELOW_NORMAL_PRIORITY_CLASS only for non-"fast" profiles
    assert_eq!(
        windows_daemon_creation_flags("eco"),
        WINDOWS_CREATE_NO_WINDOW | WINDOWS_BELOW_NORMAL_PRIORITY_CLASS
    );
    assert_eq!(
        windows_daemon_creation_flags("balanced"),
        WINDOWS_CREATE_NO_WINDOW | WINDOWS_BELOW_NORMAL_PRIORITY_CLASS
    );
    assert_eq!(windows_daemon_creation_flags("fast"), WINDOWS_CREATE_NO_WINDOW);
}

#[test]
fn rclone_gdrive_provider_hint_zero_form_oauth_error_dedup_and_tool_readiness() {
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

    // 3. Zero-form mount_google_drive_oauth command builder accepts client_id: None / "" / whitespace
    for cid in [None, Some(String::new()), Some("   ".to_string())] {
        let spec = build_mount_google_drive_command(&MountGoogleDriveOauthInput {
            remote_name: Some("origin".to_string()),
            folder: Some("HumaSync".to_string()),
            app_data: Some(false),
            client_id: cid,
            client_secret: None,
            relogin: Some(false),
            passphrase: None,
            apply_free_tier_cap: Some(true),
        })
        .expect("zero-form Google Drive command must succeed without client_id");
        assert_eq!(
            spec.args,
            vec![
                "remote",
                "mount-gdrive",
                "HumaSync",
                "--name",
                "origin",
                "--preset",
                "gdrive-free",
            ]
        );
        assert!(!spec.args.iter().any(|a| a == "--client-id"));
        assert!(spec.env.is_empty());
    }

    // 4. Error deduplication in format_cli_error & IpcError::with_detail
    let single_line = format_cli_error(
        &["remote".to_string(), "mount-gdrive".to_string()],
        &CliOutput {
            exit_code: 1,
            stdout: String::new(),
            stderr: "\x1b[31m错误: 未检测到 rclone，请运行 brew install rclone\x1b[0m\n".to_string(),
        },
    );
    assert_eq!(single_line.code, "CLI_ERROR");
    assert_eq!(
        single_line.message,
        "错误: 未检测到 rclone，请运行 brew install rclone"
    );
    assert_eq!(
        single_line.detail, None,
        "Single-line CLI error MUST NOT duplicate message into detail"
    );

    let multi_line = format_cli_error(
        &["remote".to_string(), "mount-gdrive".to_string()],
        &CliOutput {
            exit_code: 1,
            stdout: String::new(),
            stderr: "错误: 无法完成授权\n错误: 无法完成授权\n提示: 请安装 rclone 或展开高级设置\n"
                .to_string(),
        },
    );
    assert_eq!(multi_line.message, "错误: 无法完成授权");
    assert_eq!(
        multi_line.detail.as_deref(),
        Some("提示: 请安装 rclone 或展开高级设置")
    );

    let dup_direct = IpcError::with_detail("CLI_ERROR", "same error", "same error");
    assert_eq!(dup_direct.message, "same error");
    assert_eq!(dup_direct.detail, None);

    // 5. gdrive_oauth_ready readiness computation + compile-time option_env fallback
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

    // 6. Verify macOS trafficLightPosition y = 20 alignment in tauri.conf.json
    let tauri_conf: Value = serde_json::from_str(include_str!("../tauri.conf.json"))
        .expect("parse tauri.conf.json");
    let main_win = tauri_conf["app"]["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["label"] == "main")
        .expect("main window");
    assert_eq!(main_win["trafficLightPosition"]["x"], 16);
    assert_eq!(main_win["trafficLightPosition"]["y"], 20);
}

#[cfg(unix)]
#[tokio::test]
async fn mount_google_drive_oauth_zero_form_rclone_fallback_returns_gdrive_provider_hint() {
    use std::os::unix::fs::PermissionsExt;

    let (tmp, paths) = setup_temp_huma_home();
    write_sample_config(&paths);

    // Simulate what `huma remote mount-gdrive` writes in zero-form rclone fallback mode
    let _ = upsert_remote_sync(
        &paths,
        UpsertRemoteInput {
            name: "origin".to_string(),
            mode: "edit".to_string(),
            provider: "rclone".to_string(),
            url: "rclone://huma-gdrive/HumaSync".to_string(),
            quota: Some(RemoteQuotaPolicy {
                preset: Some("gdrive-free".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .expect("seed zero-form rclone gdrive remote");

    let res_dir = tmp.path().join("resources");
    let bin_dir = res_dir.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let argv_log = tmp.path().join("zero-form-argv.log");
    let fake_huma = bin_dir.join("huma");

    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$@" > "{argv}"
printf '{{"folder":"HumaSync","authMethod":"rclone-oauth","authenticatedViaBrowser":true,"message":"Mounted Google Drive via rclone"}}\n'
"#,
        argv = argv_log.display()
    );
    fs::write(&fake_huma, script).unwrap();
    fs::set_permissions(&fake_huma, fs::Permissions::from_mode(0o755)).unwrap();

    let resp = mount_google_drive_oauth(
        &paths,
        Some(res_dir),
        MountGoogleDriveOauthInput {
            remote_name: Some("origin".to_string()),
            folder: Some("HumaSync".to_string()),
            app_data: Some(false),
            client_id: None,
            client_secret: None,
            relogin: Some(false),
            passphrase: None,
            apply_free_tier_cap: Some(true),
        },
    )
    .await
    .expect("zero-form mount_google_drive_oauth succeeds");

    assert_eq!(resp.remote.name, "origin");
    assert_eq!(resp.remote.kind, "rclone");
    assert_eq!(resp.remote.provider_hint, "gdrive");
    assert!(resp.authenticated_via_browser);
    let logged_argv = fs::read_to_string(&argv_log).unwrap();
    assert!(!logged_argv.contains("--client-id"));
    assert!(logged_argv.contains("mount-gdrive"));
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
