//! Phase 1 §9 Security, Layered DLP, `HUMAENC2` Dual-Tier Envelope Encryption,
//! and Legacy v1 `HUMACMP1`/`HUMAENC1` Compatibility Acceptance Tests.

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use huma_core::crypto::{
    decode_v1_payload, decompress_humacmp1, decrypt_humaenc1, decrypt_humaenc2,
    decrypt_humaenc2_with_key, encrypt_humaenc2, has_humaenc1_magic, has_humaenc2_magic,
    has_humacmp1_magic, inspect_v1_payload, parse_humaenc2_header, verify_v1_manifest_key_hint,
    Argon2Config, EnterpriseKmsKeyProvider, HumaEnc2Compression, LegacyPayloadInspection,
    LegacySecret, LocalMockKmsBackend, PassphraseKeyProvider, X25519Identity, X25519KeyProvider,
    HUMAENC1_KDF_RAW_KEY, HUMAENC1_KDF_SCRYPT, HUMAENC2_FIXED_PREFIX_LEN, HUMAENC2_NONCE_LEN,
    HUMAENC2_TAG_LEN,
};
use huma_core::dlp::{
    secret_sha8, DefaultDlpScanner, RULE_ANTHROPIC_API_KEY, RULE_AWS_ACCESS_KEY_ID,
    RULE_AWS_SECRET_ACCESS_KEY, RULE_BEARER_TOKEN, RULE_DB_CONNECTION_URI, RULE_GITHUB_TOKEN,
    RULE_GOOGLE_API_KEY, RULE_JWT_TOKEN, RULE_OPENAI_API_KEY, RULE_PEM_PRIVATE_KEY,
    RULE_SLACK_TOKEN, RULE_STRIPE_LIVE_KEY,
};
use huma_core::{
    DlpBinaryAction, DlpBinaryVerdict, DlpCustomRule, DlpPolicy, DlpScanner, DlpStatus, EncTier,
    KeyProvider, KeyScope, ProjectId, SessionId, VaultKeyStatus, HUMAENC2_CIPHER_AES_256_GCM,
    HUMAENC2_COMP_NONE, HUMAENC2_COMP_ZSTD, HUMAENC2_MAGIC, HUMAENC2_VERSION,
};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// 1. Layered DLP — Text Sanitization & Zero Secret Leakage (§9)
// ---------------------------------------------------------------------------

#[test]
fn dlp_redacts_all_builtin_secret_classes_deterministically_with_zero_leakage() {
    let scanner = DefaultDlpScanner::new();
    let policy = DlpPolicy::enterprise_default();

    let aws_ak = "AKIAIOSFODNN7EXAMPLE";
    let aws_sts = ["ASIA", "Q3G4N5M6P7Q8R9S0"].concat();
    let aws_sk = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    let openai_legacy = ["sk-", "AbCdEf0123456789GhIjKlMnOpQrStUvWxYz"].concat();
    let openai_proj = ["sk-", "proj-", "9f8e7d6c5b4a3210fedcba9876543210ABCDEF"].concat();
    let anthropic = [
        "sk-",
        "ant-",
        "api03-9876543210abcdefghijklmnopqrstuvwxyzABCDEF",
    ]
    .concat();
    let gh_pat = ["ghp", "_0123456789abcdefghijklmnopqrstuvwxyz"].concat();
    let gh_fine = ["github_", "pat_", "11ABCDEFG0123456789_xyz9876543210UVWXYZ"].concat();
    let gemini = ["AI", "zaSyD-0123456789abcdefghijklmnopqrstu"].concat(); // exactly 39 chars
    let slack = [
        "xox",
        "b-123456789012-1234567890123-AbCdEfGhIjKlMnOpQrStUvWx",
    ]
    .concat();
    let stripe = ["sk_", "live_", "51HumaTestSecretKey0123456789abcdef"].concat();
    let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwicm9sZSI6ImFkbWluIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
    let db_creds = "huma_admin:S3cr3tP@ss_2026!";
    let db_uri = format!("postgres://{db_creds}@db.prod.internal:5432/huma_v2");
    let bearer = "liveTok_9a8b7c6d5e4f3210fedcba987654";
    let pem_key = [
        "-----BEGIN ",
        "RSA ",
        "PRIVATE KEY-----\n",
        "MIIEowIBAAKCAQEA0Z3VS5JJcds3xfn/ygWyF8PbnGy0AHB7Mhgw5xA1B2C3D4E5\n",
        "F6G7H8I9J0K1L2M3N4O5P6Q7R8S9T0U1V2W3X4Y5Z6a7b8c9d0e1f2g3h4i5j6k7\n",
        "-----END ",
        "RSA ",
        "PRIVATE KEY-----",
    ]
    .concat();

    let turn_text = format!(
        concat!(
            "部署排查记录 (Deploy Debug Notes):\n",
            "export AWS_ACCESS_KEY_ID={aws_ak}\n",
            "export AWS_SESSION_KEY={aws_sts}\n",
            "export AWS_SECRET_ACCESS_KEY={aws_sk}\n",
            "OPENAI_KEY={openai_legacy}\n",
            "OPENAI_PROJ={openai_proj}\n",
            "ANTHROPIC_API_KEY={anthropic}\n",
            "GITHUB_TOKEN={gh_pat} and {gh_fine}\n",
            "GEMINI_API_KEY={gemini}\n",
            "SLACK_BOT_TOKEN={slack}\n",
            "STRIPE_KEY={stripe}\n",
            "JWT_HEADER=Authorization: Bearer {jwt}\n",
            "DATABASE_URL={db_uri}\n",
            "Authorization: Bearer {bearer}\n",
            "SSH_KEY:\n{pem_key}\n",
            "正常代码继续执行: let hash = \"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\";\n"
        ),
        aws_ak = aws_ak,
        aws_sts = aws_sts,
        aws_sk = aws_sk,
        openai_legacy = openai_legacy,
        openai_proj = openai_proj,
        anthropic = anthropic,
        gh_pat = gh_pat,
        gh_fine = gh_fine,
        gemini = gemini,
        slack = slack,
        stripe = stripe,
        jwt = jwt,
        db_uri = db_uri,
        bearer = bearer,
        pem_key = pem_key,
    );

    let res = scanner.sanitize_text(&turn_text, &policy);
    let res_repeat = scanner.sanitize_text(&turn_text, &policy);

    // Must be 100% deterministic.
    assert_eq!(res, res_repeat);
    assert_eq!(res.status, DlpStatus::Redacted);
    assert!(!res.blocked);
    assert_eq!(res.redaction_count, 15);

    // Zero raw secret leakage across all 15 secrets.
    for secret in [
        aws_ak,
        aws_sts.as_str(),
        aws_sk,
        openai_legacy.as_str(),
        openai_proj.as_str(),
        anthropic.as_str(),
        gh_pat.as_str(),
        gh_fine.as_str(),
        gemini.as_str(),
        slack.as_str(),
        stripe.as_str(),
        jwt,
        "S3cr3tP@ss_2026!",
        bearer,
        "MIIEowIBAAKCAQEA0Z3VS5JJcds3xfn",
    ] {
        assert!(
            !res.sanitized.contains(secret),
            "secret leaked in sanitized output: {secret}"
        );
    }

    // Verify exact `[REDACTED:<RULE_ID>:<sha8>]` format for every rule class.
    let expected_placeholders = [
        (RULE_AWS_ACCESS_KEY_ID, aws_ak.as_bytes()),
        (RULE_AWS_ACCESS_KEY_ID, aws_sts.as_bytes()),
        (RULE_AWS_SECRET_ACCESS_KEY, aws_sk.as_bytes()),
        (RULE_OPENAI_API_KEY, openai_legacy.as_bytes()),
        (RULE_OPENAI_API_KEY, openai_proj.as_bytes()),
        (RULE_ANTHROPIC_API_KEY, anthropic.as_bytes()),
        (RULE_GITHUB_TOKEN, gh_pat.as_bytes()),
        (RULE_GITHUB_TOKEN, gh_fine.as_bytes()),
        (RULE_GOOGLE_API_KEY, gemini.as_bytes()),
        (RULE_SLACK_TOKEN, slack.as_bytes()),
        (RULE_STRIPE_LIVE_KEY, stripe.as_bytes()),
        (RULE_JWT_TOKEN, jwt.as_bytes()),
        (RULE_DB_CONNECTION_URI, db_creds.as_bytes()),
        (RULE_BEARER_TOKEN, bearer.as_bytes()),
        (RULE_PEM_PRIVATE_KEY, pem_key.as_bytes()),
    ];
    for (rule_id, secret_bytes) in expected_placeholders {
        let expected = format!("[REDACTED:{rule_id}:{}]", secret_sha8(secret_bytes));
        assert!(
            res.sanitized.contains(&expected),
            "missing expected deterministic placeholder {expected} in:\n{}",
            res.sanitized
        );
    }

    // Non-secret content (CJK text, normal SHA-256 hex digest, DB host) stays intact.
    assert!(res.sanitized.contains("部署排查记录"));
    assert!(res.sanitized.contains("@db.prod.internal:5432/huma_v2"));
    assert!(res
        .sanitized
        .contains("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"));

    // Verify structured findings aggregate counts accurately and never leak raw secrets.
    let total_finding_matches: u32 = res.findings.iter().map(|f| f.match_count).sum();
    assert_eq!(total_finding_matches, res.redaction_count);
    for finding in &res.findings {
        assert_eq!(finding.sample_hash8.len(), 8);
        assert!(finding
            .sample_hash8
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    }

    // Strict text-blocking policy sets `blocked = true` while still sanitizing output.
    let mut strict = DlpPolicy::enterprise_default();
    strict.block_on_text_match = true;
    let blocked_res = scanner.sanitize_text(&format!("leak {aws_ak}"), &strict);
    assert!(blocked_res.blocked);
    assert_eq!(blocked_res.status, DlpStatus::Redacted);
    assert!(!blocked_res.sanitized.contains(aws_ak));

    // Disabled policy bypasses all scanning.
    let disabled_res = scanner.sanitize_text(&format!("raw {aws_ak}"), &DlpPolicy::disabled());
    assert_eq!(disabled_res.status, DlpStatus::Clean);
    assert_eq!(disabled_res.redaction_count, 0);
    assert_eq!(disabled_res.sanitized, format!("raw {aws_ak}"));
}

#[test]
fn dlp_supports_enterprise_custom_rules_and_handles_unicode_edge_cases() {
    let scanner = DefaultDlpScanner::new();
    let mut policy = DlpPolicy::enterprise_default();
    policy.custom_rules.push(DlpCustomRule {
        id: "ACME_ERP_SECRET".to_string(),
        pattern: r"ACME-ERP-[0-9A-F]{16}".to_string(),
        description: Some("Internal ERP token".to_string()),
    });
    // Include an intentionally invalid regex alongside a valid one: scanner must not panic.
    policy.custom_rules.push(DlpCustomRule {
        id: "BROKEN_REGEX".to_string(),
        pattern: "[unclosed".to_string(),
        description: None,
    });

    let erp = "ACME-ERP-0123456789ABCDEF";
    let text = format!("🔐密钥前缀{erp}后缀🧪");
    let res = scanner.sanitize_text(&text, &policy);
    assert_eq!(res.redaction_count, 1);
    assert!(!res.sanitized.contains(erp));
    assert_eq!(
        res.sanitized,
        format!(
            "🔐密钥前缀[REDACTED:ACME_ERP_SECRET:{}]后缀🧪",
            secret_sha8(erp.as_bytes())
        )
    );
}

// ---------------------------------------------------------------------------
// 2. Layered DLP — Read-Only Binary Mirror Inspection (`.db` / `.pb`, §9)
// ---------------------------------------------------------------------------

fn build_sqlite_db_bytes(rows: &[(&str, &str)]) -> Vec<u8> {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("conversation.db");
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open sqlite");
        conn.execute_batch(
            "PRAGMA journal_mode = DELETE;
             CREATE TABLE turns (id INTEGER PRIMARY KEY, role TEXT NOT NULL, content TEXT NOT NULL);",
        )
        .expect("create table");
        for (role, content) in rows {
            conn.execute(
                "INSERT INTO turns (role, content) VALUES (?1, ?2)",
                rusqlite::params![role, content],
            )
            .expect("insert row");
        }
    }
    let bytes = std::fs::read(&db_path).expect("read sqlite db bytes");
    assert!(bytes.starts_with(b"SQLite format 3\0"));
    bytes
}

#[test]
fn dlp_binary_inspection_enforces_enterprise_and_personal_policies_on_sqlite_db() {
    let scanner = DefaultDlpScanner::new();

    // 1. Clean SQLite `.db` -> Clean verdict under both policies.
    let clean_db = build_sqlite_db_bytes(&[
        ("user", "Please refactor the FastCDC CAS module"),
        ("assistant", "Done! Commit 5ef5f32df50314e431ec8d27b599a43b41eae327 passes all tests."),
    ]);
    assert_eq!(
        scanner.inspect_binary(&clean_db, &DlpPolicy::enterprise_default()),
        DlpBinaryVerdict::Clean
    );
    assert_eq!(
        scanner.inspect_binary(&clean_db, &DlpPolicy::personal_e2ee_default()),
        DlpBinaryVerdict::Clean
    );

    // 2. SQLite `.db` with embedded plaintext OpenAI & AWS keys.
    let leaked_openai = ["sk-", "proj-", "99887766554433221100aabbccddeeffGGHHII"].concat();
    let leaked_aws = "AKIAIOSFODNN7EXAMPLE";
    let dirty_db = build_sqlite_db_bytes(&[
        ("user", &format!("Here is my key: {leaked_openai}")),
        ("assistant", &format!("Found AWS key {leaked_aws} in env")),
    ]);
    let original_snapshot = dirty_db.clone();

    // Enterprise default -> StripMirror
    match scanner.inspect_binary(&dirty_db, &DlpPolicy::enterprise_default()) {
        DlpBinaryVerdict::Matched {
            findings,
            recommended_action,
        } => {
            assert_eq!(recommended_action, DlpBinaryAction::StripMirror);
            let rule_ids: Vec<&str> = findings.iter().map(|f| f.rule_id.as_str()).collect();
            assert!(rule_ids.contains(&RULE_OPENAI_API_KEY));
            assert!(rule_ids.contains(&RULE_AWS_ACCESS_KEY_ID));
        }
        DlpBinaryVerdict::Clean => panic!("expected dirty SQLite db to match enterprise DLP"),
    }

    // Strict enterprise compliance -> BlockSession
    let mut strict_policy = DlpPolicy::enterprise_default();
    strict_policy.binary_action = DlpBinaryAction::BlockSession;
    match scanner.inspect_binary(&dirty_db, &strict_policy) {
        DlpBinaryVerdict::Matched {
            recommended_action, ..
        } => assert_eq!(recommended_action, DlpBinaryAction::BlockSession),
        DlpBinaryVerdict::Clean => panic!("expected dirty SQLite db to trigger BlockSession"),
    }

    // Personal E2EE default -> AllowWithWarning
    match scanner.inspect_binary(&dirty_db, &DlpPolicy::personal_e2ee_default()) {
        DlpBinaryVerdict::Matched {
            findings,
            recommended_action,
        } => {
            assert_eq!(recommended_action, DlpBinaryAction::AllowWithWarning);
            assert_eq!(findings.len(), 2);
        }
        DlpBinaryVerdict::Clean => panic!("expected dirty SQLite db to warn in personal E2EE"),
    }

    // Strictly read-only: binary SQLite bytes remain bit-for-bit identical.
    assert_eq!(dirty_db, original_snapshot);
}

// ---------------------------------------------------------------------------
// 3. HUMAENC2 Wire Format & Exhaustive Single-Bit Tamper Rejection (§4.3, §9)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn humaenc2_wire_layout_and_exhaustive_single_bit_tamper_detection() {
    let provider =
        PassphraseKeyProvider::with_config("tamper-test-passphrase", Argon2Config::fast_for_tests())
            .expect("init passphrase provider");
    let project_id = ProjectId::new("git-8f91a2c3d4e5f607").unwrap();
    let scope = KeyScope::Project(project_id);
    let dek = provider.active_dek(&scope).await.expect("active_dek");

    let plaintext = b"Confidential Huma v2 HPACK1 turn batch payload! ".repeat(64);

    for compress in [true, false] {
        let frame = encrypt_humaenc2(&plaintext, &dek, compress).expect("encrypt_humaenc2");
        assert!(has_humaenc2_magic(&frame));

        // Verify exact PHASE1_SPEC.md §4.3 byte layout.
        assert_eq!(&frame[0..8], HUMAENC2_MAGIC);
        assert_eq!(frame[8], HUMAENC2_VERSION);
        assert_eq!(frame[9], EncTier::E2eePassphrase.wire_tier_id()); // 0x01
        assert_eq!(frame[10], HUMAENC2_CIPHER_AES_256_GCM); // 0x01
        assert_eq!(
            frame[11],
            if compress {
                HUMAENC2_COMP_ZSTD
            } else {
                HUMAENC2_COMP_NONE
            }
        );
        let key_id_len = u16::from_be_bytes([frame[12], frame[13]]) as usize;
        assert_eq!(key_id_len, dek.key_id.len());
        assert_eq!(
            &frame[HUMAENC2_FIXED_PREFIX_LEN..HUMAENC2_FIXED_PREFIX_LEN + key_id_len],
            dek.key_id.as_bytes()
        );

        // Zero-decrypt header inspection matches exact metadata.
        let header = parse_humaenc2_header(&frame).expect("parse header");
        assert_eq!(header.version, HUMAENC2_VERSION);
        assert_eq!(header.tier, EncTier::E2eePassphrase);
        assert_eq!(header.cipher_id, HUMAENC2_CIPHER_AES_256_GCM);
        assert_eq!(
            header.compression,
            if compress {
                HumaEnc2Compression::Zstd
            } else {
                HumaEnc2Compression::None
            }
        );
        assert_eq!(header.key_id, dek.key_id);
        assert_eq!(
            header.header_len,
            HUMAENC2_FIXED_PREFIX_LEN + key_id_len + HUMAENC2_NONCE_LEN
        );
        assert_eq!(
            header.ciphertext_offset(),
            header.header_len + HUMAENC2_TAG_LEN
        );

        // Clean round-trip decrypt succeeds via KeyProvider and raw key.
        let decrypted = decrypt_humaenc2(&frame, &provider)
            .await
            .expect("decrypt_humaenc2");
        assert_eq!(decrypted, plaintext);
        let decrypted_sync =
            decrypt_humaenc2_with_key(&frame, &dek.key).expect("decrypt_humaenc2_with_key");
        assert_eq!(decrypted_sync, plaintext);

        // EXHAUSTIVE TAMPER TEST: Flip 1 bit in EVERY single byte position across
        // magic, version, tier, cipher, compression, key_id_len, key_id, nonce, tag, and ciphertext!
        for byte_idx in 0..frame.len() {
            let mut tampered = frame.clone();
            tampered[byte_idx] ^= 0x01;
            assert!(
                decrypt_humaenc2_with_key(&tampered, &dek.key).is_err(),
                "tampering byte {byte_idx} (compress={compress}) MUST fail authentication!"
            );
            assert!(
                decrypt_humaenc2(&tampered, &provider).await.is_err(),
                "provider decrypt with tampered byte {byte_idx} (compress={compress}) MUST fail!"
            );
        }

        // Explicitly tamper TierId to another VALID tier (0x01 -> 0x02 and 0x03) -> AAD MUST reject!
        for forged_tier in [0x02u8, 0x03u8] {
            let mut forged = frame.clone();
            forged[9] = forged_tier;
            // Header parses (valid wire tier), but AES-GCM AAD authentication MUST reject!
            assert!(parse_humaenc2_header(&forged).is_ok());
            assert!(decrypt_humaenc2_with_key(&forged, &dek.key).is_err());
            assert!(decrypt_humaenc2(&forged, &provider).await.is_err());
        }

        // Explicitly tamper CompressionInner to the OTHER valid codec (0x00 <-> 0x01) -> AAD MUST reject!
        let mut forged_comp = frame.clone();
        forged_comp[11] = if compress {
            HUMAENC2_COMP_NONE
        } else {
            HUMAENC2_COMP_ZSTD
        };
        assert!(parse_humaenc2_header(&forged_comp).is_ok());
        assert!(decrypt_humaenc2_with_key(&forged_comp, &dek.key).is_err());

        // Truncated frames always fail cleanly.
        for trunc_len in [0, 4, 8, 13, header.header_len, header.ciphertext_offset() - 1] {
            assert!(parse_humaenc2_header(&frame[..trunc_len]).is_err());
            assert!(decrypt_humaenc2_with_key(&frame[..trunc_len], &dek.key).is_err());
        }
    }

    // Empty plaintext round-trips cleanly with and without Zstd.
    for compress in [false, true] {
        let empty_frame = encrypt_humaenc2(b"", &dek, compress).expect("encrypt empty");
        let empty_out = decrypt_humaenc2(&empty_frame, &provider)
            .await
            .expect("decrypt empty");
        assert!(empty_out.is_empty());
    }
}

// ---------------------------------------------------------------------------
// 4. Tier 1: PassphraseKeyProvider (Argon2id), Rotation & Persistence (§9)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn passphrase_provider_argon2id_rotation_and_persistence_roundtrip() {
    // Exercise standard OWASP Argon2id parameters once end-to-end.
    let provider = PassphraseKeyProvider::new("correct-horse-battery-staple-huma-v2")
        .expect("standard Argon2id provider");
    let project_id = ProjectId::new("git-1122334455667788").unwrap();
    let scope = KeyScope::Project(project_id);

    // Encrypt obj1 with v1.
    let dek_v1 = provider.active_dek(&scope).await.expect("active dek v1");
    assert_eq!(dek_v1.key_id, "proj:git-1122334455667788:v1");
    assert_eq!(dek_v1.tier, EncTier::E2eePassphrase);
    let obj1_plain = b"Object 1 encrypted under DEK v1";
    let obj1_frame = encrypt_humaenc2(obj1_plain, &dek_v1, true).expect("encrypt obj1");

    // Calling active_dek again returns the same active v1 key.
    let dek_v1_again = provider.active_dek(&scope).await.expect("active dek v1 again");
    assert_eq!(dek_v1_again.key_id, dek_v1.key_id);
    assert_eq!(dek_v1_again.key, dek_v1.key);

    // Rotate DEK -> v2 with a fresh key_id and fresh 256-bit key material.
    let dek_v2 = provider.rotate_dek(&scope).await.expect("rotate dek v2");
    assert_eq!(dek_v2.key_id, "proj:git-1122334455667788:v2");
    assert_ne!(dek_v2.key_id, dek_v1.key_id);
    assert_ne!(dek_v2.key, dek_v1.key);
    let obj2_plain = b"Object 2 encrypted under rotated DEK v2";
    let obj2_frame = encrypt_humaenc2(obj2_plain, &dek_v2, true).expect("encrypt obj2");

    // Zero-decrypt headers report distinct key versions.
    assert_eq!(parse_humaenc2_header(&obj1_frame).unwrap().key_id, dek_v1.key_id);
    assert_eq!(parse_humaenc2_header(&obj2_frame).unwrap().key_id, dek_v2.key_id);

    // BOTH v1 and v2 objects decrypt cleanly!
    assert_eq!(decrypt_humaenc2(&obj1_frame, &provider).await.unwrap(), obj1_plain);
    assert_eq!(decrypt_humaenc2(&obj2_frame, &provider).await.unwrap(), obj2_plain);

    // Verify VaultKeyMeta status transitions (`v1` = Rotated, `v2` = Active).
    let metas = provider.export_key_metas();
    assert_eq!(metas.len(), 2);
    let m1 = metas.iter().find(|m| m.key_id == dek_v1.key_id).unwrap();
    let m2 = metas.iter().find(|m| m.key_id == dek_v2.key_id).unwrap();
    assert_eq!(m1.status, VaultKeyStatus::Rotated);
    assert_eq!(m2.status, VaultKeyStatus::Active);
    assert!(m1.kek_ref.starts_with("argon2id:v19:"));

    // Re-open fresh provider on another device with the SAME passphrase + saved salt & key metas.
    let reopened = PassphraseKeyProvider::with_salt_and_config(
        "correct-horse-battery-staple-huma-v2",
        provider.salt(),
        Argon2Config::standard(),
        metas.clone(),
    )
    .expect("reopen provider");
    assert_eq!(decrypt_humaenc2(&obj1_frame, &reopened).await.unwrap(), obj1_plain);
    assert_eq!(decrypt_humaenc2(&obj2_frame, &reopened).await.unwrap(), obj2_plain);

    // Re-open with WRONG passphrase -> unwrap MUST fail cleanly!
    let wrong = PassphraseKeyProvider::with_salt_and_config(
        "wrong-passphrase-attempt",
        provider.salt(),
        Argon2Config::standard(),
        metas,
    )
    .expect("init wrong passphrase provider");
    assert!(decrypt_humaenc2(&obj1_frame, &wrong).await.is_err());
    assert!(decrypt_humaenc2(&obj2_frame, &wrong).await.is_err());
}

// ---------------------------------------------------------------------------
// 5. Tier 2: X25519 Multi-Recipient E2EE & Member Removal Rotation (§9)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn x25519_multi_recipient_encryption_and_member_removal_rotation() {
    let alice_id = X25519Identity::generate("alice@team");
    let bob_id = X25519Identity::generate("bob@team");
    let charlie_id = X25519Identity::generate("charlie@team");

    let alice_pub = alice_id.to_recipient();
    let bob_pub = bob_id.to_recipient();
    let charlie_pub = charlie_id.to_recipient();

    let scope = KeyScope::Session(SessionId::new_random_v7());

    // Alice provisions v1 wrapped for [Alice, Bob].
    let alice_provider =
        X25519KeyProvider::new(alice_id.clone(), vec![alice_pub.clone(), bob_pub.clone()])
            .expect("alice x25519 provider");
    let dek_v1 = alice_provider.active_dek(&scope).await.expect("v1 dek");
    assert_eq!(dek_v1.tier, EncTier::E2eeX25519);

    let obj1_plain = b"Shared architecture notes between Alice and Bob";
    let obj1_frame = encrypt_humaenc2(obj1_plain, &dek_v1, true).expect("encrypt obj1");
    assert_eq!(parse_humaenc2_header(&obj1_frame).unwrap().tier, EncTier::E2eeX25519);

    // Sync VaultKeyMetas to Bob & Charlie.
    let v1_metas = alice_provider.export_key_metas();
    let bob_provider = X25519KeyProvider::from_key_metas(
        bob_id.clone(),
        vec![alice_pub.clone(), bob_pub.clone()],
        v1_metas.clone(),
    )
    .expect("bob provider");
    let charlie_provider = X25519KeyProvider::from_key_metas(
        charlie_id.clone(),
        vec![charlie_pub.clone()],
        v1_metas,
    )
    .expect("charlie provider");

    // Alice & Bob BOTH decrypt obj1; unauthorized Charlie CANNOT.
    assert_eq!(decrypt_humaenc2(&obj1_frame, &alice_provider).await.unwrap(), obj1_plain);
    assert_eq!(decrypt_humaenc2(&obj1_frame, &bob_provider).await.unwrap(), obj1_plain);
    assert!(decrypt_humaenc2(&obj1_frame, &charlie_provider).await.is_err());

    // Remove Bob, add Charlie, and rotate DEK -> v2 wrapped ONLY for [Alice, Charlie].
    assert!(alice_provider.remove_recipient("bob@team"));
    alice_provider.add_recipient(charlie_pub.clone());
    let dek_v2 = alice_provider.rotate_dek(&scope).await.expect("rotate to v2");
    assert_ne!(dek_v2.key_id, dek_v1.key_id);
    assert_ne!(dek_v2.key, dek_v1.key);

    let obj2_plain = b"Post-rotation confidential roadmap (Alice & Charlie only)";
    let obj2_frame = encrypt_humaenc2(obj2_plain, &dek_v2, true).expect("encrypt obj2");

    // Sync updated metas to Bob & Charlie.
    let v2_metas = alice_provider.export_key_metas();
    bob_provider.import_key_metas(v2_metas.clone());
    charlie_provider.import_key_metas(v2_metas);

    // Alice decrypts BOTH obj1 and obj2.
    assert_eq!(decrypt_humaenc2(&obj1_frame, &alice_provider).await.unwrap(), obj1_plain);
    assert_eq!(decrypt_humaenc2(&obj2_frame, &alice_provider).await.unwrap(), obj2_plain);

    // Charlie decrypts new obj2, but still cannot decrypt old obj1.
    assert_eq!(decrypt_humaenc2(&obj2_frame, &charlie_provider).await.unwrap(), obj2_plain);
    assert!(decrypt_humaenc2(&obj1_frame, &charlie_provider).await.is_err());

    // Removed Bob CANNOT decrypt new obj2!
    let bob_err = decrypt_humaenc2(&obj2_frame, &bob_provider)
        .await
        .expect_err("removed recipient Bob MUST fail to decrypt rotated v2 object");
    assert!(
        bob_err.to_string().contains("not authorized"),
        "unexpected error for removed recipient: {bob_err}"
    );
}

// ---------------------------------------------------------------------------
// 6. Tier 3: Enterprise KMS Revocation, Offboarding & KEK Rotation (§9)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn enterprise_kms_offboarding_revocation_and_kek_rotation() {
    let kek_v1 = "arn:aws:kms:us-east-1:111122223333:key/huma-enterprise-v1";
    let kek_v2 = "arn:aws:kms:us-east-1:111122223333:key/huma-enterprise-v2";

    let kms = Arc::new(LocalMockKmsBackend::with_kek(kek_v1));
    kms.grant_principal(kek_v1, "alice@corp.example").unwrap();
    kms.grant_principal(kek_v1, "bob@corp.example").unwrap();

    let alice = EnterpriseKmsKeyProvider::new(
        kms.clone(),
        kek_v1,
        Some("alice@corp.example".to_string()),
    );
    let bob = alice.for_principal("bob@corp.example");

    let scope = KeyScope::Project(ProjectId::new("git-abcdef0123456789").unwrap());

    // Alice encrypts obj1 under KMS DEK v1.
    let dek_v1 = alice.active_dek(&scope).await.expect("kms dek v1");
    assert_eq!(dek_v1.tier, EncTier::EnterpriseKms);
    let obj1_plain = b"Enterprise compliance session log #1";
    let obj1_frame = encrypt_humaenc2(obj1_plain, &dek_v1, true).expect("encrypt obj1");
    assert_eq!(parse_humaenc2_header(&obj1_frame).unwrap().tier, EncTier::EnterpriseKms);

    // Both Alice and Bob decrypt obj1 cleanly before offboarding.
    assert_eq!(decrypt_humaenc2(&obj1_frame, &alice).await.unwrap(), obj1_plain);
    assert_eq!(decrypt_humaenc2(&obj1_frame, &bob).await.unwrap(), obj1_plain);

    // Offboard Bob: revoke Bob's KMS principal grant -> IMMEDIATE decrypt failure for Bob!
    kms.revoke_principal(kek_v1, "bob@corp.example").unwrap();
    let bob_revoked_err = decrypt_humaenc2(&obj1_frame, &bob)
        .await
        .expect_err("offboarded principal Bob MUST fail immediately");
    assert!(
        bob_revoked_err.to_string().contains("authorization denied")
            || bob_revoked_err.to_string().contains("revoked"),
        "expected authorization/revocation error, got: {bob_revoked_err}"
    );
    // Authorized Alice still decrypts obj1 cleanly.
    assert_eq!(decrypt_humaenc2(&obj1_frame, &alice).await.unwrap(), obj1_plain);

    // Provision rotated KEK v2 (Alice only), rotate DEK -> v2, encrypt obj2.
    kms.create_kek(kek_v2).unwrap();
    kms.grant_principal(kek_v2, "alice@corp.example").unwrap();
    alice.set_active_kek_ref(kek_v2);
    let dek_v2 = alice.rotate_dek(&scope).await.expect("rotate kms dek v2");
    assert_ne!(dek_v2.key_id, dek_v1.key_id);
    let obj2_plain = b"Enterprise compliance session log #2 under KEK v2";
    let obj2_frame = encrypt_humaenc2(obj2_plain, &dek_v2, true).expect("encrypt obj2");

    // Alice decrypts BOTH obj1 (kek_v1) and obj2 (kek_v2); Bob decrypts neither.
    assert_eq!(decrypt_humaenc2(&obj1_frame, &alice).await.unwrap(), obj1_plain);
    assert_eq!(decrypt_humaenc2(&obj2_frame, &alice).await.unwrap(), obj2_plain);
    assert!(decrypt_humaenc2(&obj2_frame, &bob).await.is_err());

    // Whole-KEK crypto-shredding: revoke kek_v1 -> even Alice can no longer decrypt obj1,
    // while obj2 (under active kek_v2) continues working for Alice!
    kms.revoke_kek(kek_v1).unwrap();
    assert!(kms.is_kek_revoked(kek_v1));
    let shredded_err = decrypt_humaenc2(&obj1_frame, &alice)
        .await
        .expect_err("revoked KEK MUST fail decryption for all callers");
    assert!(
        shredded_err.to_string().contains("revoked"),
        "expected revoked error, got: {shredded_err}"
    );
    assert_eq!(decrypt_humaenc2(&obj2_frame, &alice).await.unwrap(), obj2_plain);
}

// ---------------------------------------------------------------------------
// 7. Legacy v1 `HUMACMP1` & `HUMAENC1` Exact Byte Compatibility (§4.3)
// ---------------------------------------------------------------------------

// Golden wire vectors generated directly by `packages/storage/src/crypto-codec.ts`!
const V1_PLAIN_REPEAT: &str =
    "Huma v1 legacy session turn payload: 日本語テスト + fast migration check! ";
const V1_PASSPHRASE: &str = "correct-horse-battery-staple-v1";
const V1_RAW_KEY_HEX: &str =
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

const V1_CMP_GZIP_HEX: &str = "48554d41434d5031011f8b0800000000000013f328cd4d54283354c8494d4f4cae54284e2d2ececccf5328292dca532848acccc94f4cb15278367de9b3396b5eac9af7b8b9ed71d3cec7cd1d0ada0a6989c5250ab999e9458925201dc919a9c9d98a0a1ea3e68d9a47827900c18c049180020000";
const V1_CMP_RAW_HEX: &str = "48554d41434d50310089504e470d0a1a0a010203";
const V1_CMP_LITERAL_MAGIC_HEX: &str = "48554d41434d50310048554d41434d5031016e6f742d61637475616c6c792d677a69707065642d64617461";
const V1_ENC_SCRYPT_HEX: &str = "48554d41454e43310101e33d019e9fd059fb95faae26dfd8316d865dea0eb10f6b5db2b013beb8cddd7eec8c5e00ee4782313bf1f8c570199de63a18929bf50ebc5e6acbd0a864c93d058bbdcf6608fede77dc0f76e1e2815bb7d63e761b716c9f3dd108c21593fc876bbfb821b0f7865fe9e9b27c0e40176116b29b46334f10dd37e55d442608cdaa76fe98e86cec854ee0784e3d4118560de7f357eac71ab20dc924f1b2e527129c1505cb3dfc051e75fc";
const V1_ENC_SCRYPT_UNCOMP_HEX: &str = "48554d41454e4331010124484093f402ef321cf823149ab6284035c1081abfded996d667845d66bb849de01e0532bcbacd61d3ade0e2bc9ffa028cc05be541a71151014fa6cb4724a8ea797d0c51872071151be410e779cb4c4a1c83427cfa8dfa523143ccdd78ce0f10aee2cd19838efd3e16045ff2065261f6385dc93780549ecc754a79a855634932b0be135a06b63ae0376e3a1526b310f1ae3210aeb705f99e0bc6fb7d3cfc40824c503ba2fad21fcb77f83ac1aba01154da7165658e5ab0814fecd23aa75a1344c9669cbae309873edbbb31b556aeb31c7f7806b7b7156376859e406b4d32c42f9f4a88323713bbe15cb9764c03e930a920c62718fa4004ebf48e1642c598266009287634cba775c3d86bcc1829ee088695023c43688c63a68254e26dd2d12d5586d6e58ac1059a574d1a5d08dfd846bad344e29fee7a91c4d3d9799638de38eb343cd24c2d3258f0927ab109effdca66ab720314c973e815875dd4110f4486722b75713dd856dad42ec4e5a991a2a70bcbba172443dac8a9ba9743ce182d59c9ad8084eb21618c1008c1b03f0026be826d9b142e8bab39fa3f59b01b39fe88f168e80ee328fce58d91efeb5caf9f05ca3a8c9752ac5d519600d1e4e8f8bc72967d598cc96944e1475b2ee8a0c30bfbb216ecd8ff6e2bb4f9c17bdef3c4a7c61259989667a608e1ad341ca1aa71e8c880721f151df2073852ac4173673a65c249926a43273b533fb3a7734464a2fcaa0468da54afbe8e57aa2a30a6bf445ac6a357f64a654199477a1cb22226884044669598de336f8f723667d92cbbb79b6db3f751829e1070b0b2376ad352606fc5cd80d184d98e10d1eeaf22d8a4cbdd8e26db1e1d102dbb853490f6b636579a05dff6fb5a9617107d61d85c790bcfe4cad86ecd04d16584abb7e4e0132348ca8dd71d9de8d51682f4a045404c9b366b791ad528837427c883ff8713131962a8a38021dc4d19";
const V1_ENC_RAW_KEY_HEX: &str = "48554d41454e43310102ed19c9f5a4fe8c3d976f8bb84573b586d71afcc9b2714cc57fdf7922f1d5c0888105fe2cada9898ee42fc0faec7e152fc70430f4e10359c3336c7251749a50409db07b17f7c1f594759efd2fbdc07f0cc3d6fb5a7425bad2634fb3a1ded39160644953cde33467f49859b040d7f0c25125cb7fc9da9525ef45a1d5c716b92858f3a8d981b9200317d9139f3176b099d7b7316fe92073d1c401bdf867d763bead5d8fbf17f855d38e";
const V1_KEY_HINT_SCRYPT: &str = "v1:01:e6d527ff0d82c9a002f2d7dbd5623aed:aceb178b41666c8417d51a5f241c9178";
const V1_KEY_HINT_RAW: &str = "v1:02:5e0d08ce272098b8b7c1d28e1bb941b1:0c0c8e4be80fd69825b48c0e1bb9ceea";

#[test]
fn legacy_v1_humacmp1_and_humaenc1_exact_byte_compatibility() {
    let expected_plain = V1_PLAIN_REPEAT.repeat(8).into_bytes();

    // 1. HUMACMP1 gzip (0x01)
    let cmp_gzip = hex::decode(V1_CMP_GZIP_HEX).unwrap();
    assert!(has_humacmp1_magic(&cmp_gzip));
    assert!(!has_humaenc1_magic(&cmp_gzip));
    assert_eq!(
        inspect_v1_payload(&cmp_gzip),
        LegacyPayloadInspection::Compressed { algo: Some(0x01) }
    );
    assert_eq!(decompress_humacmp1(&cmp_gzip).unwrap(), expected_plain);
    assert_eq!(decode_v1_payload(&cmp_gzip, None).unwrap(), expected_plain);

    // 2. HUMACMP1 raw/incompressible (0x00)
    let cmp_raw = hex::decode(V1_CMP_RAW_HEX).unwrap();
    let expected_png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x01, 0x02, 0x03];
    assert_eq!(
        inspect_v1_payload(&cmp_raw),
        LegacyPayloadInspection::Compressed { algo: Some(0x00) }
    );
    assert_eq!(decode_v1_payload(&cmp_raw, None).unwrap(), expected_png);

    // 3. HUMACMP1 literal-magic payload must unwrap strictly once!
    let cmp_literal = hex::decode(V1_CMP_LITERAL_MAGIC_HEX).unwrap();
    assert_eq!(
        decode_v1_payload(&cmp_literal, None).unwrap(),
        b"HUMACMP1\x01not-actually-gzipped-data"
    );

    // 4. HUMAENC1 scrypt (N=16384, r=8, p=1) + inner HUMACMP1 gzip
    let enc_scrypt = hex::decode(V1_ENC_SCRYPT_HEX).unwrap();
    assert!(has_humaenc1_magic(&enc_scrypt));
    assert_eq!(
        inspect_v1_payload(&enc_scrypt),
        LegacyPayloadInspection::Encrypted {
            version: Some(0x01),
            kdf: Some(HUMAENC1_KDF_SCRYPT),
        }
    );
    assert_eq!(
        decode_v1_payload(&enc_scrypt, Some(LegacySecret::Text(V1_PASSPHRASE))).unwrap(),
        expected_plain
    );

    // 5. HUMAENC1 scrypt without inner HUMACMP1 compression
    let enc_scrypt_uncomp = hex::decode(V1_ENC_SCRYPT_UNCOMP_HEX).unwrap();
    assert_eq!(
        decrypt_humaenc1(&enc_scrypt_uncomp, Some(LegacySecret::Text(V1_PASSPHRASE))).unwrap(),
        expected_plain
    );
    assert_eq!(
        decode_v1_payload(&enc_scrypt_uncomp, Some(LegacySecret::Text(V1_PASSPHRASE))).unwrap(),
        expected_plain
    );

    // 6. HUMAENC1 raw 32-byte key (0x02) — verify ALL input key representations interoperate!
    let enc_raw = hex::decode(V1_ENC_RAW_KEY_HEX).unwrap();
    assert_eq!(
        inspect_v1_payload(&enc_raw),
        LegacyPayloadInspection::Encrypted {
            version: Some(0x01),
            kdf: Some(HUMAENC1_KDF_RAW_KEY),
        }
    );
    let raw_key_vec = hex::decode(V1_RAW_KEY_HEX).unwrap();
    let mut raw_key_arr = [0u8; 32];
    raw_key_arr.copy_from_slice(&raw_key_vec);
    let raw_key_b64 = BASE64_STANDARD.encode(raw_key_arr);
    let hex_prefixed = format!("hex:{V1_RAW_KEY_HEX}");
    let b64_prefixed = format!("base64:{raw_key_b64}");

    for secret in [
        LegacySecret::Text(V1_RAW_KEY_HEX),
        LegacySecret::Text(&hex_prefixed),
        LegacySecret::Text(&raw_key_b64),
        LegacySecret::Text(&b64_prefixed),
        LegacySecret::RawKey(&raw_key_arr),
        LegacySecret::RawBytes(&raw_key_vec),
    ] {
        assert_eq!(
            decode_v1_payload(&enc_raw, Some(secret)).unwrap(),
            expected_plain
        );
    }

    // 7. Manifest keyHint verification compatibility.
    assert!(verify_v1_manifest_key_hint(
        LegacySecret::Text(V1_PASSPHRASE),
        V1_KEY_HINT_SCRYPT
    ));
    assert!(!verify_v1_manifest_key_hint(
        LegacySecret::Text("wrong-passphrase"),
        V1_KEY_HINT_SCRYPT
    ));
    assert!(verify_v1_manifest_key_hint(
        LegacySecret::Text(V1_RAW_KEY_HEX),
        V1_KEY_HINT_RAW
    ));
    assert!(verify_v1_manifest_key_hint(
        LegacySecret::RawKey(&raw_key_arr),
        V1_KEY_HINT_RAW
    ));
    assert!(!verify_v1_manifest_key_hint(
        LegacySecret::Text(V1_PASSPHRASE),
        V1_KEY_HINT_RAW
    ));

    // 8. Transparent fallback for raw unframed legacy bytes (with or without secret).
    let raw_legacy = b"# v2 git bundle\n1111111111111111111111111111111111111111 refs/heads/main\n";
    assert_eq!(inspect_v1_payload(raw_legacy), LegacyPayloadInspection::Raw);
    assert_eq!(decode_v1_payload(raw_legacy, None).unwrap(), raw_legacy);
    assert_eq!(
        decode_v1_payload(raw_legacy, Some(LegacySecret::Text(V1_PASSPHRASE))).unwrap(),
        raw_legacy
    );

    // 9. Error discrimination: missing secret, wrong secret, tampered IV/tag/ciphertext, truncated.
    assert!(decode_v1_payload(&enc_scrypt, None).is_err());
    assert!(decode_v1_payload(&enc_scrypt, Some(LegacySecret::Text("   "))).is_err());
    assert!(decode_v1_payload(&enc_scrypt, Some(LegacySecret::Text("wrong-pass"))).is_err());
    assert!(decode_v1_payload(&enc_scrypt, Some(LegacySecret::Text(V1_RAW_KEY_HEX))).is_err());
    assert!(decode_v1_payload(&enc_scrypt[..30], Some(LegacySecret::Text(V1_PASSPHRASE))).is_err());

    // Tamper IV, auth tag, and ciphertext body -> AES-GCM authentication MUST reject.
    for tamper_pos in [36usize, 50usize, enc_scrypt.len() - 1] {
        let mut tampered = enc_scrypt.clone();
        tampered[tamper_pos] ^= 0x01;
        assert!(
            decode_v1_payload(&tampered, Some(LegacySecret::Text(V1_PASSPHRASE))).is_err(),
            "tampered v1 byte {tamper_pos} MUST fail authentication"
        );
    }
}
