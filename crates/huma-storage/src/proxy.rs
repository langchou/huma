//! Shared HTTP/HTTPS/SOCKS5 proxy discovery & injection for Huma v2 cloud stores,
//! OAuth flows, auto-updater, and `rclone` subprocesses.
//!
//! Resolution precedence:
//!   1. Explicit override (e.g. `config.update.proxy` when supplied)
//!   2. Standard environment variables (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY`)
//!   3. OS System Proxy (macOS `scutil --proxy`, Windows `Internet Settings` registry)
//!
//! Why this exists:
//! macOS `.app` GUI bundles launched by Finder/Spotlight/LaunchServices do NOT inherit shell
//! proxy environment variables (`~/.zshrc`), and neither `reqwest` (with `default-features = false`)
//! nor Go's `net/http` (`rclone`) reads macOS System Proxy settings automatically. Without this
//! module, browser OAuth succeeds via macOS System Proxy while the backend token exchange or
//! `rclone` subprocess tries to dial `oauth2.googleapis.com:443` directly and hangs.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{OnceLock, RwLock};
use std::time::Duration;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::time::Instant;
use url::Url;

const LOOPBACK_NO_PROXY_ENTRIES: &[&str] = &["127.0.0.1", "localhost", "::1"];
const TAILNET_PROXY_USERNAME: &str = "huma";

/// Runtime configuration of the active embedded `huma-tsnet` local forward proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailnetProxyConfig {
    /// Loopback `host:port` of the `huma-tsnet` proxy (e.g. `127.0.0.1:54322`).
    pub proxy_addr: String,
    /// Per-session random secret matching `huma-tsnet`'s `Proxy-Authorization` check.
    pub proxy_secret: String,
    /// When `true`, standard Huma HTTP clients (`WebDAV`, `S3/MinIO`, etc.) automatically route
    /// Tailnet targets (`*.ts.net`, `100.64.0.0/10`, `fd7a:115c:a1e0::/48`) through `huma-tsnet`.
    pub tunnel_private_remotes: bool,
}

impl TailnetProxyConfig {
    /// Builds an authenticated loopback proxy URL (`http://huma:<secret>@127.0.0.1:<port>`).
    pub fn authenticated_proxy_url(&self) -> Result<Url, url::ParseError> {
        let mut parsed = Url::parse(&format!("http://{}", self.proxy_addr.trim()))?;
        let _ = parsed.set_username(TAILNET_PROXY_USERNAME);
        let _ = parsed.set_password(Some(&self.proxy_secret));
        Ok(parsed)
    }
}

static ACTIVE_TAILNET_PROXY: OnceLock<RwLock<Option<TailnetProxyConfig>>> = OnceLock::new();

fn active_tailnet_proxy_cell() -> &'static RwLock<Option<TailnetProxyConfig>> {
    ACTIVE_TAILNET_PROXY.get_or_init(|| RwLock::new(None))
}

/// Registers or clears the active embedded `huma-tsnet` forward proxy for dynamic Tailnet routing.
pub fn set_active_tailnet_proxy(cfg: Option<TailnetProxyConfig>) {
    if let Ok(mut guard) = active_tailnet_proxy_cell().write() {
        *guard = cfg;
    }
}

/// Returns the currently registered embedded `huma-tsnet` forward proxy, if connected.
pub fn get_active_tailnet_proxy() -> Option<TailnetProxyConfig> {
    active_tailnet_proxy_cell()
        .read()
        .ok()
        .and_then(|guard| guard.clone())
}

/// Returns `true` when `host` targets a Tailscale MagicDNS name (`*.ts.net`), Tailscale IPv4
/// CGNAT address (`100.64.0.0/10`), or Tailscale IPv6 ULA address (`fd7a:115c:a1e0::/48`).
pub fn is_tailnet_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".ts.net") {
        return true;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => is_tailnet_ipv4(v4),
            IpAddr::V6(v6) => is_tailnet_ipv6(v6),
        };
    }
    false
}

fn is_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

fn is_tailnet_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    segs[0] == 0xfd7a && segs[1] == 0x115c && segs[2] == 0xa1e0
}

/// Builds a dedicated `reqwest::Client` that unconditionally tunnels requests through the given
/// `huma-tsnet` local forward proxy (`127.0.0.1:<port>`).
pub fn build_tailnet_reqwest_client(
    proxy_addr: &str,
    proxy_secret: &str,
    timeout: Duration,
) -> Result<reqwest::Client, reqwest::Error> {
    let proxy = reqwest::Proxy::all(format!("http://{}", proxy_addr.trim()))?
        .basic_auth(TAILNET_PROXY_USERNAME, proxy_secret);
    reqwest::Client::builder()
        .user_agent("huma-v2/2.0")
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        .pool_idle_timeout(Duration::from_secs(60))
        .no_proxy()
        .proxy(proxy)
        .build()
}

/// Normalized proxy configuration resolved from explicit config, environment variables,
/// or OS system proxy settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemProxyConfig {
    pub http_proxy: Option<String>,
    pub https_proxy: Option<String>,
    pub all_proxy: Option<String>,
    pub no_proxy: Vec<String>,
}

impl SystemProxyConfig {
    pub fn is_empty(&self) -> bool {
        self.http_proxy.is_none() && self.https_proxy.is_none() && self.all_proxy.is_none()
    }

    /// Returns the highest-priority single proxy URL (`HTTPS` -> `HTTP` -> `ALL/SOCKS`).
    pub fn primary_proxy(&self) -> Option<&str> {
        self.https_proxy
            .as_deref()
            .or(self.http_proxy.as_deref())
            .or(self.all_proxy.as_deref())
    }

    /// Effective proxy URL for HTTPS traffic (`HTTPS` -> `ALL/SOCKS` -> `HTTP`).
    pub fn effective_https_proxy(&self) -> Option<&str> {
        self.https_proxy
            .as_deref()
            .or(self.all_proxy.as_deref())
            .or(self.http_proxy.as_deref())
    }

    /// Effective proxy URL for HTTP traffic (`HTTP` -> `ALL/SOCKS` -> `HTTPS`).
    pub fn effective_http_proxy(&self) -> Option<&str> {
        self.http_proxy
            .as_deref()
            .or(self.all_proxy.as_deref())
            .or(self.https_proxy.as_deref())
    }

    /// Builds a deduplicated comma-separated `NO_PROXY` list that ALWAYS bypasses loopback
    /// (`127.0.0.1`, `localhost`, `::1`) so OAuth callbacks and local endpoints never route
    /// through an external proxy.
    pub fn no_proxy_csv(&self) -> String {
        let mut out: Vec<String> = Vec::with_capacity(self.no_proxy.len() + 3);
        for item in LOOPBACK_NO_PROXY_ENTRIES
            .iter()
            .copied()
            .chain(self.no_proxy.iter().map(String::as_str))
        {
            if !out.iter().any(|existing| existing.eq_ignore_ascii_case(item)) {
                out.push(item.to_string());
            }
        }
        out.join(",")
    }
}

/// Validates and sanitizes a proxy URL for both Reqwest HTTP clients and child process env vars.
///
/// Rejects NUL bytes, CR/LF, ASCII control characters, whitespace, non-URL syntax, missing hosts,
/// and schemes outside the allowlist (`http`, `https`, `socks5`, `socks5h`, `socks4`, `socks4a`).
pub fn sanitize_proxy_url(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(
        scheme.as_str(),
        "http" | "https" | "socks5" | "socks5h" | "socks4" | "socks4a"
    ) {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty() {
        return None;
    }
    Some(trimmed.to_string())
}

/// Normalizes a single `NO_PROXY` / OS proxy-exception entry for both Go (`rclone`) and Rust
/// (`reqwest::NoProxy`).
fn sanitize_no_proxy_entry(raw: &str, allow_star: bool) -> Option<String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        || trimmed.contains(',')
        || trimmed.eq_ignore_ascii_case("<local>")
    {
        return None;
    }
    if trimmed == "*" {
        return allow_star.then(|| "*".to_string());
    }
    // Convert macOS/Windows `*.example.com` wildcard form into `.example.com` which both Go's
    // `golang.org/x/net/http/httpproxy` and `reqwest::NoProxy` honor.
    let normalized = if let Some(rest) = trimmed.strip_prefix("*.") {
        if rest.is_empty() || rest.contains('*') {
            return None;
        }
        format!(".{rest}")
    } else if trimmed.contains('*') {
        // Partial wildcards like `127.*` are not valid in standard NO_PROXY / reqwest NoProxy.
        return None;
    } else {
        trimmed.to_string()
    };
    Some(normalized)
}

fn parse_no_proxy_list(raw: &str, sep: char, allow_star: bool) -> Vec<String> {
    let mut out = Vec::new();
    for token in raw.split(sep) {
        if let Some(entry) = sanitize_no_proxy_entry(token, allow_star) {
            if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&entry)) {
                out.push(entry);
            }
        }
    }
    out
}

fn format_host_port_proxy(scheme: &str, host: &str, port: u16) -> Option<String> {
    let host = host.trim();
    if host.is_empty() || port == 0 {
        return None;
    }
    let candidate = if host.contains("://") {
        host.to_string()
    } else if host.contains(':') && !(host.starts_with('[') && host.ends_with(']')) {
        format!("{scheme}://[{host}]:{port}")
    } else {
        format!("{scheme}://{host}:{port}")
    };
    sanitize_proxy_url(&candidate)
}

/// Parses `scutil --proxy` stdout into a full [`SystemProxyConfig`] including `HTTPSProxy`,
/// `HTTPProxy`, `SOCKSProxy`, and `ExceptionsList`.
pub fn parse_macos_scutil_proxy_config(text: &str) -> SystemProxyConfig {
    let mut kv: HashMap<String, String> = HashMap::new();
    let mut no_proxy: Vec<String> = Vec::new();
    let mut in_exceptions_list = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if in_exceptions_list {
            if trimmed == "}" {
                in_exceptions_list = false;
                continue;
            }
            if let Some((_, v)) = trimmed.split_once(':') {
                if let Some(entry) = sanitize_no_proxy_entry(v, false) {
                    if !no_proxy
                        .iter()
                        .any(|existing| existing.eq_ignore_ascii_case(&entry))
                    {
                        no_proxy.push(entry);
                    }
                }
            }
            continue;
        }

        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key == "ExceptionsList" && val.contains('{') {
                if !val.contains('}') {
                    in_exceptions_list = true;
                }
                continue;
            }
            kv.insert(key.to_string(), val.to_string());
        }
    }

    let build = |scheme: &str, enable_key: &str, host_key: &str, port_key: &str| -> Option<String> {
        if kv.get(enable_key).map(String::as_str) != Some("1") {
            return None;
        }
        let host = kv.get(host_key)?.trim();
        let port: u16 = kv.get(port_key)?.trim().parse().ok()?;
        format_host_port_proxy(scheme, host, port)
    };

    let https_proxy = build("http", "HTTPSEnable", "HTTPSProxy", "HTTPSPort");
    let http_proxy = build("http", "HTTPEnable", "HTTPProxy", "HTTPPort");
    let all_proxy = build("socks5h", "SOCKSEnable", "SOCKSProxy", "SOCKSPort");

    SystemProxyConfig {
        http_proxy,
        https_proxy,
        all_proxy,
        no_proxy,
    }
}

/// Parses `scutil --proxy` stdout and returns the highest-priority enabled proxy URL
/// (`HTTPSProxy` -> `HTTPProxy` -> `SOCKSProxy`).
pub fn parse_macos_scutil_proxy(text: &str) -> Option<String> {
    parse_macos_scutil_proxy_config(text)
        .primary_proxy()
        .map(ToString::to_string)
}

/// Parses Windows `reg query "HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings"`
/// output into a [`SystemProxyConfig`].
pub fn parse_windows_reg_proxy_config(text: &str) -> SystemProxyConfig {
    let mut enabled = false;
    let mut server_raw: Option<String> = None;
    let mut override_raw: Option<String> = None;

    for line in text.lines() {
        let trimmed = line.trim();
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let key = parts[0];
        let val = parts[2..].join(" ");
        if key.eq_ignore_ascii_case("ProxyEnable") {
            enabled = val == "0x1" || val == "1";
        } else if key.eq_ignore_ascii_case("ProxyServer") {
            server_raw = Some(val);
        } else if key.eq_ignore_ascii_case("ProxyOverride") {
            override_raw = Some(val);
        }
    }

    if !enabled {
        return SystemProxyConfig::default();
    }

    let mut cfg = SystemProxyConfig::default();
    if let Some(raw) = server_raw {
        let trimmed = raw.trim();
        if trimmed.contains('=') {
            for item in trimmed.split(';') {
                let Some((proto, addr)) = item.split_once('=') else {
                    continue;
                };
                let proto_lc = proto.trim().to_ascii_lowercase();
                let addr = addr.trim();
                let default_scheme = match proto_lc.as_str() {
                    "socks" | "socks5" => "socks5h",
                    _ => "http",
                };
                let candidate = if addr.contains("://") {
                    addr.to_string()
                } else {
                    format!("{default_scheme}://{addr}")
                };
                let Some(sanitized) = sanitize_proxy_url(&candidate) else {
                    continue;
                };
                match proto_lc.as_str() {
                    "https" => cfg.https_proxy = Some(sanitized),
                    "http" => cfg.http_proxy = Some(sanitized),
                    "socks" | "socks5" => cfg.all_proxy = Some(sanitized),
                    _ => {}
                }
            }
        } else {
            let candidate = if trimmed.contains("://") {
                trimmed.to_string()
            } else {
                format!("http://{trimmed}")
            };
            if let Some(sanitized) = sanitize_proxy_url(&candidate) {
                cfg.https_proxy = Some(sanitized.clone());
                cfg.http_proxy = Some(sanitized);
            }
        }
    }

    if let Some(raw_override) = override_raw {
        cfg.no_proxy = parse_no_proxy_list(&raw_override, ';', false);
    }

    cfg
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
const SYSTEM_PROXY_CACHE_TTL: Duration = Duration::from_secs(10);

#[cfg(any(target_os = "macos", target_os = "windows"))]
struct CachedSystemProxy {
    fetched_at: Instant,
    config: SystemProxyConfig,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
static SYSTEM_PROXY_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CachedSystemProxy>>> =
    std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
fn query_os_system_proxy() -> SystemProxyConfig {
    std::process::Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| parse_macos_scutil_proxy_config(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or_default()
}

#[cfg(target_os = "windows")]
fn query_os_system_proxy() -> SystemProxyConfig {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| parse_windows_reg_proxy_config(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or_default()
}

/// Discovers the OS system proxy configuration (macOS `scutil --proxy`, Windows registry),
/// using a short in-process cache unless `refresh` is `true`.
pub fn discover_system_proxy_config(refresh: bool) -> SystemProxyConfig {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let cache = SYSTEM_PROXY_CACHE.get_or_init(|| std::sync::Mutex::new(None));
        if !refresh {
            if let Ok(guard) = cache.lock() {
                if let Some(ref entry) = *guard {
                    if entry.fetched_at.elapsed() < SYSTEM_PROXY_CACHE_TTL {
                        return entry.config.clone();
                    }
                }
            }
        }

        let discovered = query_os_system_proxy();
        if let Ok(mut guard) = cache.lock() {
            *guard = Some(CachedSystemProxy {
                fetched_at: Instant::now(),
                config: discovered.clone(),
            });
        }
        discovered
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = refresh;
        SystemProxyConfig::default()
    }
}

/// Convenience wrapper returning the primary macOS system proxy URL (cached 10s).
#[cfg(target_os = "macos")]
pub fn discover_macos_system_proxy() -> Option<String> {
    discover_system_proxy_config(false)
        .primary_proxy()
        .map(ToString::to_string)
}

fn read_env_proxy_var(names: &[&str]) -> Option<String> {
    for name in names {
        if let Ok(val) = std::env::var(name) {
            if let Some(sanitized) = sanitize_proxy_url(&val) {
                return Some(sanitized);
            }
        }
    }
    None
}

fn read_env_no_proxy() -> Vec<String> {
    let raw = std::env::var("NO_PROXY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("no_proxy")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    match raw {
        Some(s) => parse_no_proxy_list(&s, ',', true),
        None => Vec::new(),
    }
}

/// Resolves the full [`SystemProxyConfig`] using precedence:
/// `config_proxy` > environment variables > OS system proxy.
pub fn resolve_effective_proxy_config(
    config_proxy: Option<&str>,
    refresh_system_cache: bool,
) -> SystemProxyConfig {
    let env_no_proxy = read_env_no_proxy();

    if let Some(explicit) = config_proxy.and_then(sanitize_proxy_url) {
        return SystemProxyConfig {
            http_proxy: Some(explicit.clone()),
            https_proxy: Some(explicit.clone()),
            all_proxy: Some(explicit),
            no_proxy: env_no_proxy,
        };
    }

    let env_https = read_env_proxy_var(&["HTTPS_PROXY", "https_proxy"]);
    let env_http = read_env_proxy_var(&["HTTP_PROXY", "http_proxy"]);
    let env_all = read_env_proxy_var(&["ALL_PROXY", "all_proxy"]);

    if env_https.is_some() || env_http.is_some() || env_all.is_some() {
        return SystemProxyConfig {
            http_proxy: env_http,
            https_proxy: env_https,
            all_proxy: env_all,
            no_proxy: env_no_proxy,
        };
    }

    let mut sys = discover_system_proxy_config(refresh_system_cache);
    for entry in env_no_proxy {
        if !sys
            .no_proxy
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&entry))
        {
            sys.no_proxy.push(entry);
        }
    }
    sys
}

/// Resolves the single highest-priority effective proxy URL (`config_proxy` > env > OS system proxy).
pub fn resolve_effective_proxy(config_proxy: Option<&str>) -> Option<String> {
    if let Some(p) = config_proxy.and_then(sanitize_proxy_url) {
        return Some(p);
    }
    if let Some(p) = read_env_proxy_var(&[
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ]) {
        return Some(p);
    }
    discover_system_proxy_config(false)
        .effective_https_proxy()
        .map(ToString::to_string)
}

/// Normalizes a proxy URL for Go subprocesses (`rclone`), converting `socks5h://` to `socks5://`
/// because Go's SOCKS5 dialer always resolves hostnames remotely and older Go versions reject
/// the `socks5h` scheme.
pub fn normalize_proxy_url_for_go_subprocess(raw: &str) -> String {
    const SOCKS5H_PREFIX: &str = "socks5h://";
    match raw.get(..SOCKS5H_PREFIX.len()) {
        Some(prefix) if prefix.eq_ignore_ascii_case(SOCKS5H_PREFIX) => {
            format!(
                "socks5://{}",
                raw.get(SOCKS5H_PREFIX.len()..).unwrap_or_default()
            )
        }
        _ => raw.to_string(),
    }
}

/// Returns a display-safe proxy URL with embedded userinfo (`user:pass@`), query strings, and
/// fragments stripped so logs and user-facing errors never leak proxy credentials.
pub fn redact_proxy_url_for_display(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(mut parsed) = Url::parse(trimmed) {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.set_fragment(None);
        let mut rendered = parsed.to_string();
        if parsed.path() == "/" && !trimmed.ends_with('/') && rendered.ends_with('/') {
            rendered.pop();
        }
        return rendered;
    }
    if let Some(scheme_end) = trimmed.find("://") {
        let after_scheme = &trimmed[scheme_end + 3..];
        let auth_end = after_scheme
            .find(['/', '?', '#'])
            .unwrap_or(after_scheme.len());
        let authority = &after_scheme[..auth_end];
        if let Some(at_idx) = authority.rfind('@') {
            return format!(
                "{}{}{}",
                &trimmed[..scheme_end + 3],
                &authority[at_idx + 1..],
                &after_scheme[auth_end..]
            );
        }
    }
    trimmed.to_string()
}

/// Returns a display-safe (credential-redacted), Go-normalized effective HTTPS proxy URL matching
/// the `HTTPS_PROXY` environment variable injected into Go subprocesses (`rclone`).
pub fn display_https_proxy_for_subprocess(config: &SystemProxyConfig) -> Option<String> {
    config
        .effective_https_proxy()
        .map(normalize_proxy_url_for_go_subprocess)
        .map(|url| redact_proxy_url_for_display(&url))
}

/// Computes the exact proxy environment variables to inject into child processes (such as `rclone`).
///
/// Returns an empty vector when no proxy is configured so direct connections remain untouched.
pub fn proxy_env_vars_for_subprocess(config: &SystemProxyConfig) -> Vec<(&'static str, String)> {
    if config.is_empty() {
        return Vec::new();
    }

    let mut vars = Vec::with_capacity(8);
    if let Some(https_url) = config
        .effective_https_proxy()
        .map(normalize_proxy_url_for_go_subprocess)
    {
        vars.push(("HTTPS_PROXY", https_url.clone()));
        vars.push(("https_proxy", https_url));
    }
    if let Some(http_url) = config
        .effective_http_proxy()
        .map(normalize_proxy_url_for_go_subprocess)
    {
        vars.push(("HTTP_PROXY", http_url.clone()));
        vars.push(("http_proxy", http_url));
    }
    if let Some(all_url) = config
        .all_proxy
        .as_deref()
        .map(normalize_proxy_url_for_go_subprocess)
    {
        vars.push(("ALL_PROXY", all_url.clone()));
        vars.push(("all_proxy", all_url));
    }

    let no_proxy = config.no_proxy_csv();
    vars.push(("NO_PROXY", no_proxy.clone()));
    vars.push(("no_proxy", no_proxy));
    vars
}

/// Injects resolved proxy environment variables into a `tokio::process::Command` (e.g. `rclone`),
/// returning the display-safe (credential-redacted), Go-normalized effective HTTPS proxy URL
/// applied (if any).
pub fn apply_proxy_env_to_tokio_command(
    cmd: &mut tokio::process::Command,
    config_proxy: Option<&str>,
    refresh_system_cache: bool,
) -> Option<String> {
    let cfg = resolve_effective_proxy_config(config_proxy, refresh_system_cache);
    let display_proxy = display_https_proxy_for_subprocess(&cfg);
    for (k, v) in proxy_env_vars_for_subprocess(&cfg) {
        cmd.env(k, v);
    }
    display_proxy
}

/// Applies resolved proxy settings (including loopback-safe `NoProxy` and dynamic Tailnet
/// tunneling for `*.ts.net` / `100.64.0.0/10` hosts) to a `reqwest::ClientBuilder`.
pub fn apply_proxy_to_reqwest_builder(
    builder: reqwest::ClientBuilder,
    config_proxy: Option<&str>,
    refresh_system_cache: bool,
) -> reqwest::ClientBuilder {
    let cfg = resolve_effective_proxy_config(config_proxy, refresh_system_cache);
    let mut builder = builder.no_proxy();

    // Dynamic Tailnet tunnel evaluated FIRST per request: when embedded Tailscale is connected
    // with `tunnel_private_remotes == true`, private Tailnet hosts route through `huma-tsnet`
    // while normal public hosts fall through cleanly to OS/config proxies below.
    builder = builder.proxy(reqwest::Proxy::custom(|url| {
        let host = url.host_str()?;
        if !is_tailnet_host(host) {
            return None;
        }
        let ts = get_active_tailnet_proxy()?;
        if !ts.tunnel_private_remotes {
            return None;
        }
        ts.authenticated_proxy_url().ok()
    }));

    if cfg.is_empty() {
        return builder;
    }

    let no_proxy_csv = cfg.no_proxy_csv();
    let https_url = cfg.effective_https_proxy();
    let http_url = cfg.effective_http_proxy();

    if https_url == http_url {
        if let Some(url) = https_url {
            if let Ok(mut proxy) = reqwest::Proxy::all(url) {
                proxy = proxy.no_proxy(reqwest::NoProxy::from_string(&no_proxy_csv));
                builder = builder.proxy(proxy);
            }
        }
    } else {
        if let Some(url) = https_url {
            if let Ok(mut proxy) = reqwest::Proxy::https(url) {
                proxy = proxy.no_proxy(reqwest::NoProxy::from_string(&no_proxy_csv));
                builder = builder.proxy(proxy);
            }
        }
        if let Some(url) = http_url {
            if let Ok(mut proxy) = reqwest::Proxy::http(url) {
                proxy = proxy.no_proxy(reqwest::NoProxy::from_string(&no_proxy_csv));
                builder = builder.proxy(proxy);
            }
        }
    }

    builder
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn parse_macos_scutil_proxy_extracts_protocols_and_exceptions() {
        let scutil = r#"<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
    1 : 192.168.0.0/16
    2 : localhost
    3 : *.local
    4 : <local>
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
        let cfg = parse_macos_scutil_proxy_config(scutil);
        assert_eq!(cfg.https_proxy.as_deref(), Some("http://127.0.0.1:7891"));
        assert_eq!(cfg.http_proxy.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(cfg.all_proxy.as_deref(), Some("socks5h://127.0.0.1:7892"));
        assert_eq!(cfg.primary_proxy(), Some("http://127.0.0.1:7891"));
        assert_eq!(
            cfg.no_proxy,
            vec!["127.0.0.1", "192.168.0.0/16", "localhost", ".local"]
        );

        let csv = cfg.no_proxy_csv();
        assert!(csv.contains("127.0.0.1"));
        assert!(csv.contains("localhost"));
        assert!(csv.contains("::1"));
        assert!(csv.contains(".local"));
        assert!(!csv.contains("<local>"));
        assert!(!csv.contains("*.local"));
    }

    #[test]
    fn subprocess_env_vars_normalize_socks5h_and_always_set_http_https_and_loopback_no_proxy() {
        let socks_only = parse_macos_scutil_proxy_config(
            r#"<dictionary> {
  HTTPEnable : 0
  HTTPSEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 1080
  SOCKSProxy : 127.0.0.1
}"#,
        );
        let env_map: HashMap<&str, String> =
            proxy_env_vars_for_subprocess(&socks_only).into_iter().collect();
        // Go's net/http ignores ALL_PROXY, so HTTPS_PROXY & HTTP_PROXY must also be populated
        // with Go-compatible `socks5://`.
        assert_eq!(
            env_map.get("HTTPS_PROXY").map(String::as_str),
            Some("socks5://127.0.0.1:1080")
        );
        assert_eq!(
            env_map.get("HTTP_PROXY").map(String::as_str),
            Some("socks5://127.0.0.1:1080")
        );
        assert_eq!(
            env_map.get("ALL_PROXY").map(String::as_str),
            Some("socks5://127.0.0.1:1080")
        );
        let no_proxy = env_map.get("NO_PROXY").unwrap();
        assert!(no_proxy.contains("127.0.0.1"));
        assert!(no_proxy.contains("localhost"));
        assert!(no_proxy.contains("::1"));

        let empty = SystemProxyConfig::default();
        assert!(proxy_env_vars_for_subprocess(&empty).is_empty());
    }

    #[test]
    fn parse_windows_reg_proxy_handles_single_and_per_protocol_values() {
        let single = r#"
HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Internet Settings
    ProxyEnable    REG_DWORD    0x1
    ProxyServer    REG_SZ    127.0.0.1:7890
    ProxyOverride    REG_SZ    localhost;127.*;*.local;<local>
"#;
        let cfg = parse_windows_reg_proxy_config(single);
        assert_eq!(cfg.https_proxy.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(cfg.http_proxy.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(cfg.no_proxy, vec!["localhost", ".local"]);

        let per_proto = r#"
HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Internet Settings
    ProxyEnable    REG_DWORD    0x1
    ProxyServer    REG_SZ    http=127.0.0.1:8080;https=127.0.0.1:8443;socks=127.0.0.1:1080
"#;
        let cfg2 = parse_windows_reg_proxy_config(per_proto);
        assert_eq!(cfg2.http_proxy.as_deref(), Some("http://127.0.0.1:8080"));
        assert_eq!(cfg2.https_proxy.as_deref(), Some("http://127.0.0.1:8443"));
        assert_eq!(cfg2.all_proxy.as_deref(), Some("socks5h://127.0.0.1:1080"));

        let disabled = r#"
HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Internet Settings
    ProxyEnable    REG_DWORD    0x0
    ProxyServer    REG_SZ    127.0.0.1:7890
"#;
        assert!(parse_windows_reg_proxy_config(disabled).is_empty());
    }

    #[tokio::test]
    async fn reqwest_builder_with_proxy_still_bypasses_loopback_servers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        });

        // Point proxy to an unreachable port (`127.0.0.1:1`); loopback requests MUST bypass it
        // via `NO_PROXY` and succeed against the local test server directly.
        let client = apply_proxy_to_reqwest_builder(
            reqwest::Client::builder().timeout(Duration::from_secs(3)),
            Some("http://127.0.0.1:1"),
            false,
        )
        .build()
        .unwrap();

        let body = client
            .get(format!("http://{addr}/health"))
            .send()
            .await
            .expect("loopback request must bypass proxy via NO_PROXY")
            .text()
            .await
            .unwrap();
        assert_eq!(body, "ok");
        server.await.unwrap();
    }

    #[test]
    fn normalize_proxy_url_for_go_subprocess_handles_non_ascii_without_panic() {
        // Multi-byte UTF-8 characters spanning byte index 10 must never panic.
        let idn = "http://a中b.com";
        assert_eq!(sanitize_proxy_url(idn).as_deref(), Some(idn));
        assert_eq!(normalize_proxy_url_for_go_subprocess(idn), idn);

        let non_ascii_auth = "http://u:密@127.0.0.1:7890";
        assert_eq!(
            sanitize_proxy_url(non_ascii_auth).as_deref(),
            Some(non_ascii_auth)
        );
        assert_eq!(
            normalize_proxy_url_for_go_subprocess(non_ascii_auth),
            non_ascii_auth
        );

        assert_eq!(
            normalize_proxy_url_for_go_subprocess("socks5h://u:密@127.0.0.1:1080"),
            "socks5://u:密@127.0.0.1:1080"
        );
        assert_eq!(
            normalize_proxy_url_for_go_subprocess("SOCKS5H://127.0.0.1:1080"),
            "socks5://127.0.0.1:1080"
        );
        assert_eq!(
            normalize_proxy_url_for_go_subprocess("中文测试字符串"),
            "中文测试字符串"
        );
    }

    #[test]
    fn display_proxy_redacts_credentials_and_matches_go_normalized_effective_https_proxy() {
        // 1. Credential redaction across HTTP, SOCKS5, IPv6, non-ASCII passwords, and query strings.
        assert_eq!(
            redact_proxy_url_for_display("http://alice:supersecret@127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );
        assert_eq!(
            redact_proxy_url_for_display("socks5://user:密@127.0.0.1:1080"),
            "socks5://127.0.0.1:1080"
        );
        assert_eq!(
            redact_proxy_url_for_display("http://alice:pass@[::1]:8080"),
            "http://[::1]:8080"
        );
        assert_eq!(
            redact_proxy_url_for_display("http://alice:pass@proxy.example.com:8080/?token=secret"),
            "http://proxy.example.com:8080"
        );
        assert_eq!(
            redact_proxy_url_for_display("http://127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );

        // 2. When HTTP + ALL/SOCKS are enabled without HTTPS, effective_https_proxy() picks ALL
        //    and diagnostic display reports Go-normalized `socks5://` matching HTTPS_PROXY.
        let http_and_socks = parse_macos_scutil_proxy_config(
            r#"<dictionary> {
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 1080
  SOCKSProxy : 127.0.0.1
}"#,
        );
        let env_map: HashMap<&str, String> = proxy_env_vars_for_subprocess(&http_and_socks)
            .into_iter()
            .collect();
        assert_eq!(
            env_map.get("HTTPS_PROXY").map(String::as_str),
            Some("socks5://127.0.0.1:1080")
        );
        assert_eq!(
            display_https_proxy_for_subprocess(&http_and_socks).as_deref(),
            Some("socks5://127.0.0.1:1080")
        );

        // 3. apply_proxy_env_to_tokio_command returns Go-normalized, credential-redacted display URL.
        let mut cmd = tokio::process::Command::new("true");
        let displayed = apply_proxy_env_to_tokio_command(
            &mut cmd,
            Some("socks5h://alice:topsecret@127.0.0.1:1080"),
            false,
        );
        assert_eq!(displayed.as_deref(), Some("socks5://127.0.0.1:1080"));
    }

    #[test]
    fn parse_macos_scutil_proxy_handles_single_line_empty_exceptions_list() {
        let scutil_spaced = r#"<dictionary> {
  ExceptionsList : <array> { }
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
        let cfg = parse_macos_scutil_proxy_config(scutil_spaced);
        assert_eq!(cfg.https_proxy.as_deref(), Some("http://127.0.0.1:7891"));
        assert_eq!(cfg.http_proxy.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(cfg.all_proxy.as_deref(), Some("socks5h://127.0.0.1:7892"));
        assert!(cfg.no_proxy.is_empty());

        let scutil_compact = r#"<dictionary> {
  ExceptionsList : <array> {}
  HTTPSEnable : 1
  HTTPSPort : 8443
  HTTPSProxy : 127.0.0.1
}"#;
        let cfg2 = parse_macos_scutil_proxy_config(scutil_compact);
        assert_eq!(cfg2.https_proxy.as_deref(), Some("http://127.0.0.1:8443"));
        assert!(cfg2.no_proxy.is_empty());
    }
}
