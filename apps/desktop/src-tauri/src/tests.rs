use crate::cli::{install_bundled_cli_atomic, run_git_checked};
use crate::commands::{canonicalize_reveal_target, validate_external_http_url};
use crate::config::{
    clear_remote_credentials, detect_harnesses_in_home, has_remote_credentials,
    has_remote_encryption, load_config, load_credentials, load_desktop_prefs, save_credentials,
    set_harness_enabled, set_language, update_config, write_json_atomic, CredentialsFile,
    StoredRemoteCredential,
};
use crate::daemon::{get_daemon_status_sync, parse_windows_tasklist_csv_contains_pid};
use crate::git::{
    build_git_pull_args, build_git_push_args, git_list_refs_sync, git_log_sync,
    parse_ahead_behind, parse_for_each_ref_checkpoints, parse_for_each_ref_local,
    parse_for_each_ref_remote, parse_git_log_output,
};
use crate::paths::{
    validate_cli_value, validate_git_ref_arg, validate_remote_name, validate_safe_segment,
    HumaPaths,
};
use crate::remotes::{
    infer_provider_hint, list_remotes_sync, normalize_remote_url_for_provider, upsert_remote,
    UpsertRemoteParams,
};
use crate::sessions::{get_session_detail, list_projects_sync};
use crate::types::{ConfigPatch, UpdatePhase};
use crate::updater::{
    aggregate_multi_version_changelog, apply_mirror_prefix, build_linux_appimage_relaunch_script,
    build_updater_http_client, compare_semver, extract_localized_markdown, is_version_newer,
    parse_content_range, parse_latest_manifest_json, parse_semver, parse_sha256_sums,
    send_safe_get, validate_manifest_asset_url, validate_updater_url, RecentReleaseEntry,
    RollingSpeedTracker, UpdaterManager,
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
    assert!(
        normalize_remote_url_for_provider("git-remote", "https://github.com/org/repo.git").is_ok()
    );

    let (tmp, _paths) = setup_temp_huma_home();
    let canonical = canonicalize_reveal_target(&tmp.path().to_string_lossy()).expect("canonical");
    assert!(canonical.is_absolute());
    assert!(!canonical.to_string_lossy().starts_with('-'));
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
            set_as_default: None,
            endpoint: None,
            region: None,
            account_id: None,
            access_key_id: None,
            secret_access_key: None,
            session_token: None,
            username: None,
            password: None,
            bearer_token: None,
            encryption_passphrase: None,
            clear_encryption: None,
            init_local_bare_repo: Some(true),
        },
    )
    .await
    .expect_err("non-empty directory must refuse git init --bare");

    assert_eq!(err.code, "INVALID_INPUT");
    assert!(!non_empty_dir.join("HEAD").exists());
}
