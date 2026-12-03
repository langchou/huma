//! Built-in high-confidence DLP rules and Aho-Corasick pre-filter index.
//!
//! All built-in patterns are compiled once via [`OnceLock`] and paired with
//! literal trigger prefixes so clean turns bypass regex evaluation entirely.

use crate::error::{CoreError, CoreResult};
use crate::traits::DlpCustomRule;
use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use regex::Regex;
use std::sync::OnceLock;

pub const RULE_PEM_PRIVATE_KEY: &str = "PEM_PRIVATE_KEY";
pub const RULE_ANTHROPIC_API_KEY: &str = "ANTHROPIC_API_KEY";
pub const RULE_OPENAI_API_KEY: &str = "OPENAI_API_KEY";
pub const RULE_AWS_ACCESS_KEY_ID: &str = "AWS_ACCESS_KEY_ID";
pub const RULE_AWS_SECRET_ACCESS_KEY: &str = "AWS_SECRET_ACCESS_KEY";
pub const RULE_GITHUB_TOKEN: &str = "GITHUB_TOKEN";
pub const RULE_GOOGLE_API_KEY: &str = "GOOGLE_API_KEY";
pub const RULE_SLACK_TOKEN: &str = "SLACK_TOKEN";
pub const RULE_STRIPE_LIVE_KEY: &str = "STRIPE_LIVE_KEY";
pub const RULE_JWT_TOKEN: &str = "JWT_TOKEN";
pub const RULE_DB_CONNECTION_URI: &str = "DB_CONNECTION_URI";
pub const RULE_BEARER_TOKEN: &str = "BEARER_TOKEN";

/// All built-in rule identifiers in deterministic priority order.
pub const BUILTIN_RULE_IDS: &[&str] = &[
    RULE_PEM_PRIVATE_KEY,
    RULE_ANTHROPIC_API_KEY,
    RULE_OPENAI_API_KEY,
    RULE_AWS_ACCESS_KEY_ID,
    RULE_GITHUB_TOKEN,
    RULE_GOOGLE_API_KEY,
    RULE_SLACK_TOKEN,
    RULE_STRIPE_LIVE_KEY,
    RULE_JWT_TOKEN,
    RULE_AWS_SECRET_ACCESS_KEY,
    RULE_DB_CONNECTION_URI,
    RULE_BEARER_TOKEN,
];

/// Priority assigned to enterprise custom rules (above generic Bearer tokens,
/// below ultra-specific PEM / vendor-prefixed rules unless the match is disjoint).
pub const CUSTOM_RULE_PRIORITY: u8 = 75;

/// Compiled built-in DLP detection rule.
pub struct BuiltinRule {
    pub id: &'static str,
    pub description: &'static str,
    pub priority: u8,
    /// Capture group index representing the secret span (`0` = full match, `1` = secret value).
    pub capture_group: usize,
    /// Lowercase ASCII literal triggers fed into the shared Aho-Corasick prefilter.
    pub triggers: &'static [&'static str],
    /// Whether this rule has a strict vendor prefix suitable for binary varint-unframed scanning.
    pub binary_prefix_anchored: bool,
    pub regex: Regex,
    pub validator: Option<fn(&str) -> bool>,
}

/// Shared compiled built-in rule table and Aho-Corasick pre-filter automaton.
pub struct CompiledBuiltinRules {
    pub rules: Vec<BuiltinRule>,
    pub prefilter: AhoCorasick,
    /// Maps each Aho-Corasick pattern index to a bitmask of candidate `rules` indices.
    pub pattern_rule_masks: Vec<u32>,
}

struct BuiltinRuleSpec {
    id: &'static str,
    description: &'static str,
    priority: u8,
    capture_group: usize,
    triggers: &'static [&'static str],
    binary_prefix_anchored: bool,
    pattern: &'static str,
    validator: Option<fn(&str) -> bool>,
}

const BUILTIN_SPECS: &[BuiltinRuleSpec] = &[
    BuiltinRuleSpec {
        id: RULE_PEM_PRIVATE_KEY,
        description: "PEM-encoded private key block",
        priority: 100,
        capture_group: 0,
        triggers: &["-----begin "],
        binary_prefix_anchored: true,
        pattern: r"(?s)-----BEGIN (?:RSA |EC |OPENSSH |DSA |ENCRYPTED |PGP )?PRIVATE KEY-----.+?-----END (?:RSA |EC |OPENSSH |DSA |ENCRYPTED |PGP )?PRIVATE KEY-----",
        validator: Some(validate_pem_private_key),
    },
    BuiltinRuleSpec {
        id: RULE_ANTHROPIC_API_KEY,
        description: "Anthropic API key",
        priority: 95,
        capture_group: 0,
        triggers: &["sk-ant-"],
        binary_prefix_anchored: true,
        pattern: r"\bsk-ant-(?:api\d{2}-|admin\d{2}-)?[A-Za-z0-9_-]{20,}",
        validator: None,
    },
    BuiltinRuleSpec {
        id: RULE_OPENAI_API_KEY,
        description: "OpenAI API key",
        priority: 90,
        capture_group: 0,
        triggers: &["sk-"],
        binary_prefix_anchored: false,
        pattern: r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{20,}",
        validator: Some(validate_openai_key),
    },
    BuiltinRuleSpec {
        id: RULE_AWS_ACCESS_KEY_ID,
        description: "AWS Access Key ID",
        priority: 90,
        capture_group: 0,
        triggers: &["akia", "asia"],
        binary_prefix_anchored: true,
        pattern: r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
        validator: None,
    },
    BuiltinRuleSpec {
        id: RULE_GITHUB_TOKEN,
        description: "GitHub personal access or OAuth token",
        priority: 90,
        capture_group: 0,
        triggers: &["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"],
        binary_prefix_anchored: true,
        pattern: r"\b(?:gh[pousr]_[A-Za-z0-9]{20,255}|github_pat_[A-Za-z0-9_]{20,255})\b",
        validator: None,
    },
    BuiltinRuleSpec {
        id: RULE_GOOGLE_API_KEY,
        description: "Google / Gemini API key",
        priority: 90,
        capture_group: 0,
        triggers: &["aiza"],
        binary_prefix_anchored: true,
        pattern: r"\bAIza[0-9A-Za-z_-]{35,}",
        validator: Some(validate_google_api_key),
    },
    BuiltinRuleSpec {
        id: RULE_SLACK_TOKEN,
        description: "Slack API token",
        priority: 90,
        capture_group: 0,
        triggers: &["xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-"],
        binary_prefix_anchored: true,
        pattern: r"\bxox[baprs]-[0-9A-Za-z-]{15,249}[0-9A-Za-z]\b",
        validator: None,
    },
    BuiltinRuleSpec {
        id: RULE_STRIPE_LIVE_KEY,
        description: "Stripe live secret or restricted API key",
        priority: 90,
        capture_group: 0,
        triggers: &["sk_live_", "rk_live_"],
        binary_prefix_anchored: true,
        pattern: r"\b(?:sk|rk)_live_[0-9A-Za-z]{20,255}\b",
        validator: None,
    },
    BuiltinRuleSpec {
        id: RULE_JWT_TOKEN,
        description: "JSON Web Token (JWT)",
        priority: 85,
        capture_group: 0,
        triggers: &["eyj"],
        binary_prefix_anchored: true,
        pattern: r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
        validator: None,
    },
    BuiltinRuleSpec {
        id: RULE_AWS_SECRET_ACCESS_KEY,
        description: "AWS Secret Access Key",
        priority: 80,
        capture_group: 1,
        triggers: &[
            "aws_secret",
            "aws-secret",
            "awssecret",
            "secret_access_key",
            "secret-access-key",
            "secretaccesskey",
        ],
        binary_prefix_anchored: false,
        pattern: r#"(?i)(?:aws[_-]?secret(?:[_-]?access)?[_-]?key|secret[_-]?access[_-]?key)\s*[:=]\s*["']?([A-Za-z0-9/+=]{40,})["']?"#,
        validator: Some(validate_aws_secret_key),
    },
    BuiltinRuleSpec {
        id: RULE_DB_CONNECTION_URI,
        description: "Database or message broker URI with embedded credentials",
        priority: 80,
        capture_group: 1,
        triggers: &[
            "postgres://",
            "postgresql://",
            "mysql://",
            "mongodb://",
            "mongodb+srv://",
            "redis://",
            "rediss://",
            "amqp://",
            "amqps://",
        ],
        binary_prefix_anchored: false,
        pattern: r#"(?i)(?:postgres|postgresql|mysql|mongodb(?:\+srv)?|rediss?|amqps?)://([^:\s/"'<>]*:[^\s/"'<>]+)@[^\s/@"'<>]+"#,
        validator: Some(validate_db_credentials),
    },
    BuiltinRuleSpec {
        id: RULE_BEARER_TOKEN,
        description: "High-entropy Authorization Bearer token",
        priority: 50,
        capture_group: 1,
        triggers: &["bearer ", "bearer\t"],
        binary_prefix_anchored: false,
        pattern: r#"(?i)(?:authorization\s*[:=]\s*["']?\s*)?bearer[ \t]+([A-Za-z0-9._~+/=-]{20,})"#,
        validator: Some(validate_bearer_token),
    },
];

static COMPILED_BUILTINS: OnceLock<CompiledBuiltinRules> = OnceLock::new();

/// Returns the lazily initialized global built-in rule set and Aho-Corasick pre-filter.
pub fn builtin_rules() -> &'static CompiledBuiltinRules {
    COMPILED_BUILTINS.get_or_init(|| {
        debug_assert!(BUILTIN_SPECS.len() <= 32, "bitmask assumes <= 32 built-in rules");
        let mut rules = Vec::with_capacity(BUILTIN_SPECS.len());
        let mut patterns: Vec<&'static str> = Vec::new();
        let mut pattern_rule_masks: Vec<u32> = Vec::new();

        for (idx, spec) in BUILTIN_SPECS.iter().enumerate() {
            let regex = Regex::new(spec.pattern)
                .unwrap_or_else(|e| panic!("invalid built-in DLP regex for {}: {e}", spec.id));
            let bit = 1u32 << idx;
            for &trigger in spec.triggers {
                if let Some(pos) = patterns.iter().position(|&p| p == trigger) {
                    pattern_rule_masks[pos] |= bit;
                } else {
                    patterns.push(trigger);
                    pattern_rule_masks.push(bit);
                }
            }
            rules.push(BuiltinRule {
                id: spec.id,
                description: spec.description,
                priority: spec.priority,
                capture_group: spec.capture_group,
                triggers: spec.triggers,
                binary_prefix_anchored: spec.binary_prefix_anchored,
                regex,
                validator: spec.validator,
            });
        }

        let prefilter = AhoCorasickBuilder::new()
            .ascii_case_insensitive(true)
            .build(&patterns)
            .expect("built-in DLP Aho-Corasick prefilter must compile");

        CompiledBuiltinRules {
            rules,
            prefilter,
            pattern_rule_masks,
        }
    })
}

/// Validates and compiles an enterprise custom DLP rule before saving policy configuration.
pub fn compile_custom_rule(rule: &DlpCustomRule) -> CoreResult<Regex> {
    if rule.id.trim().is_empty() {
        return Err(CoreError::InvalidIdentifier {
            kind: "DlpCustomRule",
            value: rule.id.clone(),
            reason: "rule id cannot be empty".to_string(),
        });
    }
    if rule.pattern.is_empty() {
        return Err(CoreError::InvalidIdentifier {
            kind: "DlpCustomRule",
            value: rule.id.clone(),
            reason: "regex pattern cannot be empty".to_string(),
        });
    }
    Regex::new(&rule.pattern).map_err(|e| {
        CoreError::Other(format!(
            "invalid custom DLP regex for rule '{}': {e}",
            rule.id
        ))
    })
}

/// Computes Shannon entropy in bits per byte for ASCII secret heuristics.
pub(crate) fn shannon_entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for b in s.bytes() {
        counts[b as usize] += 1;
    }
    let len = s.len() as f64;
    let mut entropy = 0.0f64;
    for &c in &counts {
        if c > 0 {
            let p = (c as f64) / len;
            entropy -= p * p.log2();
        }
    }
    entropy
}

fn distinct_byte_count(s: &str) -> usize {
    let mut seen = [false; 256];
    let mut count = 0;
    for b in s.bytes() {
        if !seen[b as usize] {
            seen[b as usize] = true;
            count += 1;
        }
    }
    count
}

fn char_class_count(s: &str) -> u8 {
    let mut has_lower = false;
    let mut has_upper = false;
    let mut has_digit = false;
    for b in s.bytes() {
        if b.is_ascii_lowercase() {
            has_lower = true;
        } else if b.is_ascii_uppercase() {
            has_upper = true;
        } else if b.is_ascii_digit() {
            has_digit = true;
        }
    }
    u8::from(has_lower) + u8::from(has_upper) + u8::from(has_digit)
}

fn validate_pem_private_key(matched: &str) -> bool {
    matched.len() <= 32_768
}

fn validate_openai_key(matched: &str) -> bool {
    // Dedicated ANTHROPIC_API_KEY rule handles `sk-ant-*`.
    if matched.starts_with("sk-ant-") {
        return false;
    }
    // Prefixed OpenAI key formats are unambiguous.
    if matched.starts_with("sk-proj-")
        || matched.starts_with("sk-svcacct-")
        || matched.starts_with("sk-admin-")
    {
        return distinct_byte_count(matched) >= 4;
    }
    let body = match matched.strip_prefix("sk-") {
        Some(b) => b,
        None => return false,
    };
    if distinct_byte_count(body) < 4 {
        return false;
    }
    // Reject kebab-case identifiers such as `sk-navigation-header-container`
    // (all lowercase ASCII with >= 2 hyphens, no digits, no uppercase).
    let hyphen_count = body.bytes().filter(|&b| b == b'-').count();
    let has_digit = body.bytes().any(|b| b.is_ascii_digit());
    let has_upper = body.bytes().any(|b| b.is_ascii_uppercase());
    if hyphen_count >= 2 && !has_digit && !has_upper {
        return false;
    }
    true
}

fn validate_google_api_key(matched: &str) -> bool {
    matched.len() == 39
}

fn validate_aws_secret_key(secret: &str) -> bool {
    secret.len() == 40
        && char_class_count(secret) >= 2
        && distinct_byte_count(secret) >= 8
        && shannon_entropy(secret) >= 3.0
}

fn validate_db_credentials(creds: &str) -> bool {
    let Some((_user, pass)) = creds.split_once(':') else {
        return false;
    };
    if pass.is_empty() {
        return false;
    }
    // Skip obvious template placeholders like `${DB_PASS}` or `<password>`.
    if (pass.starts_with("${") && pass.ends_with('}'))
        || (pass.starts_with('<') && pass.ends_with('>'))
    {
        return false;
    }
    true
}

fn validate_bearer_token(tok: &str) -> bool {
    if tok.len() < 20 {
        return false;
    }
    if (tok.starts_with("${") && tok.ends_with('}'))
        || (tok.starts_with('<') && tok.ends_with('>'))
    {
        return false;
    }
    char_class_count(tok) >= 2 && shannon_entropy(tok) >= 3.2
}
