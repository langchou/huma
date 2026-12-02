import {
  accessSync,
  constants as fsConstants,
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createHumaPaths } from "@huma/core";

export const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "::1", "[::1]"]);
export const ALLOWED_PROXY_PROTOCOLS = new Set([
  "http:",
  "https:",
  "socks4:",
  "socks4a:",
  "socks5:",
  "socks5h:",
]);
export const SOCKS_PROXY_PROTOCOLS = new Set(["socks4:", "socks4a:", "socks5:", "socks5h:"]);
export const RETRYABLE_HTTP_STATUSES = new Set([502, 503, 504]);
export const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);
const NULL_BODY_STATUSES = new Set([101, 204, 205, 304]);

export const MAX_REDIRECTS = 5;
export const FAST_CHECK_NO_RETRY_THRESHOLD_MS = 2_500;
export const DEFAULT_MAX_RETRIES = 2;
export const DEFAULT_DOWNLOAD_IDLE_STALL_MS = 30_000;
export const DEFAULT_DOWNLOAD_CONNECT_TIMEOUT_MS = 15_000;
export const DEFAULT_DOWNLOAD_MAX_RESUME_RETRIES = 4;
const DOWNLOAD_RESUME_BACKOFF_MS = [2_000, 4_000, 8_000, 16_000] as const;

const SCUTIL_PATH = "/usr/sbin/scutil";
const SCUTIL_TIMEOUT_MS = 1_500;
const SCUTIL_CACHE_TTL_MS = 30_000;
const SCUTIL_FAILURE_CACHE_TTL_MS = 5_000;
const CURL_CANDIDATE_PATHS = ["/usr/bin/curl", "/bin/curl"] as const;

const AMBIENT_PROXY_ENV_KEYS = [
  "HTTP_PROXY",
  "http_proxy",
  "HTTPS_PROXY",
  "https_proxy",
  "ALL_PROXY",
  "all_proxy",
] as const;

const PROXY_ENV_KEYS_TO_STRIP = [
  ...AMBIENT_PROXY_ENV_KEYS,
  "NO_PROXY",
  "no_proxy",
] as const;

const CONTROL_CHAR_OR_WHITESPACE_RE = /[\x00-\x1f\x7f\s]/;
const CONTROL_CHAR_RE = /[\x00-\x1f\x7f]/;
const HEADER_NAME_INVALID_RE = /[\x00-\x1f\x7f\s:]/;
const HEADER_VALUE_CTL_RE = /[\x00-\x08\x0a-\x1f\x7f]/;
const BARE_HOST_PORT_RE = /^(?:\[[0-9a-fA-F:]+\]|[A-Za-z0-9.-]+):(\d{1,5})$/;
const IPV4_CIDR_RE = /^(\d{1,3}(?:\.\d{1,3}){0,3})\/(\d{1,2})$/;

export class UpdateSecurityError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "UpdateSecurityError";
  }
}

export interface ScutilProxyConfig {
  readonly httpEnable: boolean;
  readonly httpProxy?: string;
  readonly httpPort?: number;
  readonly httpsEnable: boolean;
  readonly httpsProxy?: string;
  readonly httpsPort?: number;
  readonly socksEnable: boolean;
  readonly socksProxy?: string;
  readonly socksPort?: number;
  readonly exceptionsList: readonly string[];
}

export interface UpdatePreferences {
  readonly mirror?: string;
  readonly proxy?: string;
}

export type ProxySource = "update-config" | "env" | "macos-scutil";

export interface ResolvedProxy {
  readonly url: string;
  readonly protocol: string;
  readonly source: ProxySource;
}

export interface ShouldBypassProxyOptions {
  readonly env?: Record<string, string | undefined>;
  readonly exceptionsList?: readonly string[];
}

export interface ResolveProxyOptions {
  readonly env?: Record<string, string | undefined>;
  readonly updateProxy?: string;
  readonly platform?: NodeJS.Platform;
  readonly scutilConfig?: ScutilProxyConfig | null;
  readonly readSystemProxy?: () => ScutilProxyConfig | null;
}

export interface CurlSingleHopRequest {
  readonly url: URL;
  readonly headers: Record<string, string>;
  readonly timeoutMs: number;
  readonly proxyUrl: string | null;
  readonly env?: Record<string, string | undefined>;
  readonly curlBinaryPath?: string;
}

export type CurlSingleHopRunner = (req: CurlSingleHopRequest) => Promise<Response>;

export interface ResilientFetchOptions {
  readonly label: string;
  readonly headers: Record<string, string>;
  readonly timeoutMs: number;
  readonly env?: Record<string, string | undefined>;
  readonly ambientEnv?: Record<string, string | undefined>;
  readonly updateProxy?: string;
  readonly fetchImpl?: typeof fetch;
  readonly validateUrl: (urlString: string, label: string) => URL;
  readonly networkErrorHint?: string;
  readonly platform?: NodeJS.Platform;
  readonly scutilConfig?: ScutilProxyConfig | null;
  readonly readSystemProxy?: () => ScutilProxyConfig | null;
  readonly allowCurlFallback?: boolean;
  readonly curlBinaryPath?: string;
  readonly curlRunner?: CurlSingleHopRunner;
  readonly retryDelayMs?: (retryIndex: number) => number;
}

export interface ResilientDownloadOptions {
  readonly label: string;
  readonly headers: Record<string, string>;
  readonly idleTimeoutMs?: number;
  readonly connectTimeoutMs?: number;
  readonly maxResumeRetries?: number;
  readonly expectedSize?: number;
  readonly env?: Record<string, string | undefined>;
  readonly ambientEnv?: Record<string, string | undefined>;
  readonly updateProxy?: string;
  readonly mirrorUrl?: string;
  readonly fetchImpl?: typeof fetch;
  readonly validateUrl: (urlString: string, label: string) => URL;
  readonly networkErrorHint?: string;
  readonly platform?: NodeJS.Platform;
  readonly scutilConfig?: ScutilProxyConfig | null;
  readonly readSystemProxy?: () => ScutilProxyConfig | null;
  readonly allowCurlFallback?: boolean;
  readonly curlBinaryPath?: string;
  readonly retryDelayMs?: (retryIndex: number) => number;
  readonly onProgress?: (receivedBytes: number, totalBytes: number | null) => void;
  readonly onResetProgress?: () => void;
  readonly onResolvedSource?: (source: "mirror" | "direct") => void;
}

// ---------------------------------------------------------------------------
// IPv4 / loopback / proxy URL validation helpers
// ---------------------------------------------------------------------------

function stripBrackets(host: string): string {
  return host.startsWith("[") && host.endsWith("]") ? host.slice(1, -1) : host;
}

function normalizeHostForMatching(hostname: string): string {
  const unbracketed = stripBrackets(hostname.trim().toLowerCase());
  return unbracketed.endsWith(".") ? unbracketed.slice(0, -1) : unbracketed;
}

function parseIpv4Parts(raw: string, allowShortPrefix: boolean): number | null {
  const parts = raw.split(".");
  if (allowShortPrefix) {
    if (parts.length < 1 || parts.length > 4) {
      return null;
    }
  } else if (parts.length !== 4) {
    return null;
  }

  let value = 0;
  for (let i = 0; i < 4; i += 1) {
    const part = parts[i];
    if (part === undefined) {
      value = (value << 8) >>> 0;
      continue;
    }
    if (!/^\d{1,3}$/.test(part)) {
      return null;
    }
    if (part.length > 1 && part.startsWith("0")) {
      return null;
    }
    const octet = Number.parseInt(part, 10);
    if (!Number.isInteger(octet) || octet < 0 || octet > 255) {
      return null;
    }
    value = ((value << 8) | octet) >>> 0;
  }
  return value;
}

function parseIpv4(host: string): number | null {
  return parseIpv4Parts(host, false);
}

function matchesIpv4Cidr(host: string, cidrPattern: string): boolean {
  const match = IPV4_CIDR_RE.exec(cidrPattern);
  if (!match) {
    return false;
  }
  const netIp = parseIpv4Parts(match[1]!, true);
  const hostIp = parseIpv4(host);
  const prefix = Number.parseInt(match[2]!, 10);
  if (netIp === null || hostIp === null || !Number.isInteger(prefix) || prefix < 0 || prefix > 32) {
    return false;
  }
  if (prefix === 0) {
    return true;
  }
  const mask = (0xffffffff << (32 - prefix)) >>> 0;
  return ((hostIp & mask) >>> 0) === ((netIp & mask) >>> 0);
}

export function isLoopbackHost(hostname: string): boolean {
  const raw = hostname.trim().toLowerCase();
  if (LOOPBACK_HOSTS.has(raw)) {
    return true;
  }
  const normalized = normalizeHostForMatching(raw);
  if (normalized === "localhost" || normalized.endsWith(".localhost") || normalized === "::1") {
    return true;
  }
  const ipv4 = parseIpv4(normalized);
  if (ipv4 !== null && (ipv4 >>> 24) === 127) {
    return true;
  }
  return false;
}

export function isSocksProxyProtocol(protocol: string): boolean {
  return SOCKS_PROXY_PROTOCOLS.has(protocol.trim().toLowerCase());
}

function parseValidPort(raw: string): number | undefined {
  const trimmed = raw.trim();
  if (!/^\d{1,5}$/.test(trimmed)) {
    return undefined;
  }
  const port = Number.parseInt(trimmed, 10);
  return Number.isInteger(port) && port >= 1 && port <= 65535 ? port : undefined;
}

/**
 * Validates and normalizes a proxy URL.
 * Allows http:, https:, socks4:, socks4a:, socks5:, socks5h: and rejects control characters.
 */
export function validateProxyUrl(raw: string): string | null {
  if (typeof raw !== "string") {
    return null;
  }
  const trimmed = raw.trim();
  if (trimmed.length === 0 || CONTROL_CHAR_OR_WHITESPACE_RE.test(trimmed)) {
    return null;
  }

  let candidate = trimmed;
  if (!candidate.includes("://")) {
    const bareMatch = BARE_HOST_PORT_RE.exec(candidate);
    if (!bareMatch) {
      return null;
    }
    if (parseValidPort(bareMatch[1]!) === undefined) {
      return null;
    }
    candidate = `http://${candidate}`;
  }

  let parsed: URL;
  try {
    parsed = new URL(candidate);
  } catch {
    return null;
  }

  const protocol = parsed.protocol.toLowerCase();
  if (!ALLOWED_PROXY_PROTOCOLS.has(protocol)) {
    return null;
  }
  if (!parsed.hostname || CONTROL_CHAR_RE.test(parsed.hostname)) {
    return null;
  }
  if (parsed.port && parseValidPort(parsed.port) === undefined) {
    return null;
  }

  const href = parsed.href;
  if (parsed.pathname === "/" && !parsed.search && !parsed.hash && href.endsWith("/")) {
    return href.slice(0, -1);
  }
  return href;
}

/**
 * Safely reads optional `update` preferences (`mirror`, `proxy`) from `~/.huma/config.json`
 * without mutating or failing on unrelated/missing config files.
 */
export function readUpdatePreferences(humaHome?: string): UpdatePreferences {
  try {
    const { configPath } = createHumaPaths(humaHome);
    if (!existsSync(configPath)) {
      return {};
    }
    const raw = JSON.parse(readFileSync(configPath, "utf-8")) as { update?: unknown };
    if (!raw || typeof raw !== "object" || !raw.update || typeof raw.update !== "object" || Array.isArray(raw.update)) {
      return {};
    }
    const updateObj = raw.update as Record<string, unknown>;
    const mirror =
      typeof updateObj.mirror === "string" && updateObj.mirror.trim().length > 0
        ? updateObj.mirror.trim()
        : undefined;
    const proxy =
      typeof updateObj.proxy === "string" && updateObj.proxy.trim().length > 0
        ? updateObj.proxy.trim()
        : undefined;
    return {
      ...(mirror !== undefined ? { mirror } : {}),
      ...(proxy !== undefined ? { proxy } : {}),
    };
  } catch {
    return {};
  }
}

/**
 * Validates a download mirror prefix URL.
 * Allows https: (or http: strictly on loopback hosts for hermetic tests),
 * rejecting credentials, query strings, fragments, whitespace, and control characters.
 */
export function validateMirrorUrl(raw: string): string | null {
  if (typeof raw !== "string") {
    return null;
  }
  const trimmed = raw.trim();
  if (
    trimmed.length === 0 ||
    CONTROL_CHAR_OR_WHITESPACE_RE.test(trimmed) ||
    trimmed.includes("?") ||
    trimmed.includes("#")
  ) {
    return null;
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }

  const protocol = parsed.protocol.toLowerCase();
  const hostname = parsed.hostname.toLowerCase();
  const allowedScheme =
    protocol === "https:" || (protocol === "http:" && LOOPBACK_HOSTS.has(hostname));
  if (!allowedScheme || !hostname) {
    return null;
  }
  if (parsed.username.length > 0 || parsed.password.length > 0) {
    return null;
  }
  if (parsed.search.length > 0 || parsed.hash.length > 0) {
    return null;
  }
  if (parsed.port && parseValidPort(parsed.port) === undefined) {
    return null;
  }

  return parsed.href.replace(/\/+$/, "");
}

/**
 * Rewrites an `https://github.com/...` release download URL through a validated mirror prefix
 * (`<mirrorPrefix>/https://github.com/...`). Returns `null` if the target is not an HTTPS
 * `github.com` URL, contains embedded credentials or control characters, or if the mirror prefix fails validation.
 */
export function rewriteUrlWithMirror(targetUrl: string, mirrorRaw: string): string | null {
  const normalizedMirror = validateMirrorUrl(mirrorRaw);
  if (!normalizedMirror) {
    return null;
  }
  if (typeof targetUrl !== "string" || CONTROL_CHAR_OR_WHITESPACE_RE.test(targetUrl)) {
    return null;
  }
  let target: URL;
  try {
    target = new URL(targetUrl);
  } catch {
    return null;
  }
  if (target.username.length > 0 || target.password.length > 0) {
    return null;
  }
  if (target.protocol.toLowerCase() !== "https:" || target.hostname.toLowerCase() !== "github.com") {
    return null;
  }
  return `${normalizedMirror}/${target.href}`;
}

// ---------------------------------------------------------------------------
// macOS `scutil --proxy` parsing & cached discovery
// ---------------------------------------------------------------------------

/**
 * Pure parser for `/usr/sbin/scutil --proxy` output.
 */
export function parseScutilProxyOutput(output: string): ScutilProxyConfig {
  let httpEnable = false;
  let httpProxy: string | undefined;
  let httpPort: number | undefined;
  let httpsEnable = false;
  let httpsProxy: string | undefined;
  let httpsPort: number | undefined;
  let socksEnable = false;
  let socksProxy: string | undefined;
  let socksPort: number | undefined;
  const exceptionsList: string[] = [];

  let depth = 0;
  let rootDepth = 0;
  let inExceptionsList = false;
  let exceptionsDepth = -1;

  for (const rawLine of output.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) {
      continue;
    }

    if (/^<(dictionary|array)>\s*\{$/.test(line)) {
      depth += 1;
      if (rootDepth === 0 && line.startsWith("<dictionary>")) {
        rootDepth = depth;
      }
      continue;
    }

    if (line === "}") {
      if (inExceptionsList && depth === exceptionsDepth) {
        inExceptionsList = false;
        exceptionsDepth = -1;
      }
      depth = Math.max(0, depth - 1);
      continue;
    }

    if (inExceptionsList && depth === exceptionsDepth) {
      const itemMatch = /^\d+\s*:\s*(.+)$/.exec(line);
      if (itemMatch) {
        const entry = itemMatch[1]!.trim();
        if (entry.length > 0 && !CONTROL_CHAR_RE.test(entry)) {
          exceptionsList.push(entry);
        }
      }
      continue;
    }

    const nestedStart = /^([^:]+?)\s*:\s*<(array|dictionary)>\s*\{$/.exec(line);
    if (nestedStart) {
      const key = nestedStart[1]!.trim();
      const kind = nestedStart[2]!;
      const atTopLevel = depth === rootDepth;
      depth += 1;
      if (atTopLevel && key === "ExceptionsList" && kind === "array") {
        inExceptionsList = true;
        exceptionsDepth = depth;
      }
      continue;
    }

    if (depth !== rootDepth) {
      continue;
    }

    const kvMatch = /^([A-Za-z0-9_]+)\s*:\s*(.+)$/.exec(line);
    if (!kvMatch) {
      continue;
    }
    const key = kvMatch[1]!;
    const value = kvMatch[2]!.trim();

    switch (key) {
      case "HTTPEnable":
        httpEnable = value === "1" || value.toLowerCase() === "true";
        break;
      case "HTTPProxy":
        if (value.length > 0) httpProxy = value;
        break;
      case "HTTPPort":
        httpPort = parseValidPort(value);
        break;
      case "HTTPSEnable":
        httpsEnable = value === "1" || value.toLowerCase() === "true";
        break;
      case "HTTPSProxy":
        if (value.length > 0) httpsProxy = value;
        break;
      case "HTTPSPort":
        httpsPort = parseValidPort(value);
        break;
      case "SOCKSEnable":
        socksEnable = value === "1" || value.toLowerCase() === "true";
        break;
      case "SOCKSProxy":
        if (value.length > 0) socksProxy = value;
        break;
      case "SOCKSPort":
        socksPort = parseValidPort(value);
        break;
      default:
        break;
    }
  }

  return {
    httpEnable,
    ...(httpProxy !== undefined ? { httpProxy } : {}),
    ...(httpPort !== undefined ? { httpPort } : {}),
    httpsEnable,
    ...(httpsProxy !== undefined ? { httpsProxy } : {}),
    ...(httpsPort !== undefined ? { httpsPort } : {}),
    socksEnable,
    ...(socksProxy !== undefined ? { socksProxy } : {}),
    ...(socksPort !== undefined ? { socksPort } : {}),
    exceptionsList,
  };
}

let cachedScutilProxy: {
  readonly fetchedAt: number;
  readonly ttlMs: number;
  readonly config: ScutilProxyConfig | null;
} | null = null;

export function clearScutilProxyCache(): void {
  cachedScutilProxy = null;
}

/**
 * Queries `/usr/sbin/scutil --proxy` on macOS with a short timeout and in-memory cache.
 * Never throws; returns null on non-macOS platforms or if scutil fails/times out.
 */
export function getMacOsSystemProxy(options?: {
  readonly bypassCache?: boolean;
  readonly timeoutMs?: number;
}): ScutilProxyConfig | null {
  if (process.platform !== "darwin") {
    return null;
  }

  const now = Date.now();
  if (
    !options?.bypassCache &&
    cachedScutilProxy &&
    now - cachedScutilProxy.fetchedAt < cachedScutilProxy.ttlMs
  ) {
    return cachedScutilProxy.config;
  }

  try {
    const proc = Bun.spawnSync([SCUTIL_PATH, "--proxy"], {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
      timeout: options?.timeoutMs ?? SCUTIL_TIMEOUT_MS,
    });
    if (proc.exitCode !== 0) {
      cachedScutilProxy = {
        fetchedAt: now,
        ttlMs: SCUTIL_FAILURE_CACHE_TTL_MS,
        config: null,
      };
      return null;
    }
    const output = proc.stdout.toString();
    const parsed = parseScutilProxyOutput(output);
    cachedScutilProxy = {
      fetchedAt: now,
      ttlMs: SCUTIL_CACHE_TTL_MS,
      config: parsed,
    };
    return parsed;
  } catch {
    cachedScutilProxy = {
      fetchedAt: now,
      ttlMs: SCUTIL_FAILURE_CACHE_TTL_MS,
      config: null,
    };
    return null;
  }
}

// ---------------------------------------------------------------------------
// Bypass matching & proxy resolution
// ---------------------------------------------------------------------------

function splitHostAndPortPattern(pattern: string): { host: string; port?: string } {
  const bracketed = /^\[([^\]]+)\](?::(\d{1,5}))?$/.exec(pattern);
  if (bracketed) {
    return { host: bracketed[1]!, port: bracketed[2] };
  }
  const firstColon = pattern.indexOf(":");
  const lastColon = pattern.lastIndexOf(":");
  if (firstColon !== -1 && firstColon === lastColon) {
    const portPart = pattern.slice(lastColon + 1);
    if (/^\d{1,5}$/.test(portPart)) {
      return { host: pattern.slice(0, lastColon), port: portPart };
    }
  }
  return { host: pattern };
}

function matchesBypassPattern(normalizedHost: string, effectivePort: string, rawPattern: string): boolean {
  const pattern = rawPattern.trim();
  if (!pattern) {
    return false;
  }

  if (pattern === "*") {
    return true;
  }

  if (pattern.toLowerCase() === "<local>") {
    return !normalizedHost.includes(".") && !normalizedHost.includes(":");
  }

  if (pattern.includes("/")) {
    return matchesIpv4Cidr(normalizedHost, pattern);
  }

  const { host: rawPatternHost, port: patternPort } = splitHostAndPortPattern(pattern);
  if (patternPort !== undefined && patternPort !== effectivePort) {
    return false;
  }

  const patHost = normalizeHostForMatching(rawPatternHost);
  if (!patHost) {
    return false;
  }

  if (patHost.startsWith("*.")) {
    const suffix = patHost.slice(2);
    return suffix.length > 0 && normalizedHost.endsWith(`.${suffix}`);
  }

  if (patHost.startsWith(".")) {
    const suffix = patHost.slice(1);
    return suffix.length > 0 && (normalizedHost === suffix || normalizedHost.endsWith(`.${suffix}`));
  }

  return normalizedHost === patHost;
}

/**
 * Determines whether a target URL should bypass proxy routing.
 * Always bypasses loopback hosts (127.0.0.1, localhost, ::1, [::1]),
 * respects NO_PROXY/no_proxy, and supports exact hosts, *.domain, .domain,
 * IPv4 CIDR (e.g. 192.168.0.0/16), and <local>.
 */
export function shouldBypassProxy(
  urlOrString: URL | string,
  options?: ShouldBypassProxyOptions,
): boolean {
  let url: URL;
  try {
    url = urlOrString instanceof URL ? urlOrString : new URL(urlOrString);
  } catch {
    return false;
  }

  if (isLoopbackHost(url.hostname)) {
    return true;
  }

  const normalizedHost = normalizeHostForMatching(url.hostname);
  const effectivePort =
    url.port || (url.protocol === "https:" ? "443" : url.protocol === "http:" ? "80" : "");

  const env = options?.env ?? process.env;
  const noProxyRaw =
    typeof env.NO_PROXY === "string" && env.NO_PROXY.trim().length > 0
      ? env.NO_PROXY
      : env.no_proxy;
  if (typeof noProxyRaw === "string" && noProxyRaw.trim().length > 0) {
    for (const part of noProxyRaw.split(",")) {
      if (matchesBypassPattern(normalizedHost, effectivePort, part)) {
        return true;
      }
    }
  }

  if (options?.exceptionsList && options.exceptionsList.length > 0) {
    for (const entry of options.exceptionsList) {
      if (matchesBypassPattern(normalizedHost, effectivePort, entry)) {
        return true;
      }
    }
  }

  return false;
}

function buildScutilProxyUrl(
  defaultScheme: "http" | "socks5h",
  rawHost: string,
  port?: number,
): string | null {
  const host = rawHost.trim();
  if (!host || CONTROL_CHAR_OR_WHITESPACE_RE.test(host)) {
    return null;
  }

  if (host.includes("://")) {
    const validated = validateProxyUrl(host);
    if (!validated) {
      return null;
    }
    if (port !== undefined) {
      try {
        const parsed = new URL(validated);
        if (!parsed.port) {
          parsed.port = String(port);
          return validateProxyUrl(parsed.href);
        }
      } catch {
        return null;
      }
    }
    return validated;
  }

  // Bare scutil host without scheme: require an explicit valid port either inline (`host:port`) or via `*Port`.
  const bareMatch = BARE_HOST_PORT_RE.exec(host);
  if (bareMatch) {
    if (parseValidPort(bareMatch[1]!) === undefined) {
      return null;
    }
    return validateProxyUrl(`${defaultScheme}://${host}`);
  }

  if (port === undefined) {
    return null;
  }

  const colonCount = (host.match(/:/g) ?? []).length;
  const formattedHost = colonCount >= 2 && !host.startsWith("[") ? `[${host}]` : host;
  return validateProxyUrl(`${defaultScheme}://${formattedHost}:${port}`);
}

/**
 * Resolves the effective proxy URL for a target HTTP/HTTPS URL:
 * 1. Always bypasses loopback and NO_PROXY/no_proxy.
 * 2. Checks explicit env vars first (HTTPS_PROXY/https_proxy, HTTP_PROXY/http_proxy, ALL_PROXY/all_proxy).
 * 3. Falls back to macOS `scutil --proxy` auto-discovery on darwin, honoring ExceptionsList.
 */
export function resolveProxyForUrl(
  urlOrString: URL | string,
  options?: ResolveProxyOptions,
): ResolvedProxy | null {
  let url: URL;
  try {
    url = urlOrString instanceof URL ? urlOrString : new URL(urlOrString);
  } catch {
    return null;
  }

  const targetProtocol = url.protocol.toLowerCase();
  if (targetProtocol !== "https:" && targetProtocol !== "http:") {
    return null;
  }

  const env = options?.env ?? process.env;
  if (shouldBypassProxy(url, { env })) {
    return null;
  }

  // 1. Dedicated Huma update proxy (`HUMA_UPDATE_PROXY` env > `config.update.proxy`) takes highest priority
  if (typeof env.HUMA_UPDATE_PROXY === "string" && env.HUMA_UPDATE_PROXY.trim().length > 0) {
    const validated = validateProxyUrl(env.HUMA_UPDATE_PROXY);
    if (!validated) {
      return null;
    }
    return {
      url: validated,
      protocol: new URL(validated).protocol.toLowerCase(),
      source: "env",
    };
  }

  if (typeof options?.updateProxy === "string" && options.updateProxy.trim().length > 0) {
    const validated = validateProxyUrl(options.updateProxy);
    if (!validated) {
      return null;
    }
    return {
      url: validated,
      protocol: new URL(validated).protocol.toLowerCase(),
      source: "update-config",
    };
  }

  // 2. Explicit standard proxy environment variables take precedence over system proxy
  const envCandidates =
    targetProtocol === "https:"
      ? [env.HTTPS_PROXY, env.https_proxy, env.ALL_PROXY, env.all_proxy]
      : [env.HTTP_PROXY, env.http_proxy, env.ALL_PROXY, env.all_proxy];

  for (const rawCandidate of envCandidates) {
    if (typeof rawCandidate === "string" && rawCandidate.trim().length > 0) {
      const validated = validateProxyUrl(rawCandidate);
      if (!validated) {
        return null;
      }
      return {
        url: validated,
        protocol: new URL(validated).protocol.toLowerCase(),
        source: "env",
      };
    }
  }

  // 2. macOS system proxy auto-discovery via `scutil --proxy`
  const platform = options?.platform ?? process.platform;
  let scutil: ScutilProxyConfig | null = null;
  if (options?.scutilConfig !== undefined) {
    scutil = options.scutilConfig;
  } else if (options?.readSystemProxy) {
    scutil = options.readSystemProxy();
  } else if (platform === "darwin") {
    scutil = getMacOsSystemProxy();
  }

  if (!scutil) {
    return null;
  }

  if (shouldBypassProxy(url, { env, exceptionsList: scutil.exceptionsList })) {
    return null;
  }

  let candidateUrl: string | null = null;
  if (targetProtocol === "https:") {
    if (scutil.httpsEnable && scutil.httpsProxy) {
      candidateUrl = buildScutilProxyUrl("http", scutil.httpsProxy, scutil.httpsPort);
    }
    if (!candidateUrl && scutil.socksEnable && scutil.socksProxy) {
      candidateUrl = buildScutilProxyUrl("socks5h", scutil.socksProxy, scutil.socksPort);
    }
  } else {
    if (scutil.httpEnable && scutil.httpProxy) {
      candidateUrl = buildScutilProxyUrl("http", scutil.httpProxy, scutil.httpPort);
    }
    if (!candidateUrl && scutil.socksEnable && scutil.socksProxy) {
      candidateUrl = buildScutilProxyUrl("socks5h", scutil.socksProxy, scutil.socksPort);
    }
  }

  if (!candidateUrl) {
    return null;
  }

  return {
    url: candidateUrl,
    protocol: new URL(candidateUrl).protocol.toLowerCase(),
    source: "macos-scutil",
  };
}

// ---------------------------------------------------------------------------
// Error classification & retry backoff
// ---------------------------------------------------------------------------

function collectErrorChain(error: unknown): Array<{ name: string; code: string; message: string }> {
  const chain: Array<{ name: string; code: string; message: string }> = [];
  let current: unknown = error;
  for (let depth = 0; depth < 5 && current !== undefined && current !== null; depth += 1) {
    if (typeof current === "object") {
      const obj = current as { name?: unknown; code?: unknown; message?: unknown; cause?: unknown };
      chain.push({
        name: typeof obj.name === "string" ? obj.name : "",
        code: typeof obj.code === "string" ? obj.code : "",
        message: typeof obj.message === "string" ? obj.message : String(current),
      });
      current = obj.cause;
    } else {
      chain.push({ name: "", code: "", message: String(current) });
      break;
    }
  }
  return chain;
}

const RETRYABLE_ERROR_CODES = new Set([
  "ECONNRESET",
  "ETIMEDOUT",
  "EPIPE",
  "EAI_AGAIN",
  "ECONNABORTED",
  "ENETUNREACH",
  "EHOSTUNREACH",
  "UND_ERR_SOCKET",
  "UND_ERR_CONNECT_TIMEOUT",
  "UND_ERR_HEADERS_TIMEOUT",
  "UND_ERR_BODY_TIMEOUT",
]);

const RETRYABLE_ERROR_MESSAGE_RE =
  /econnreset|connection reset|socket.*closed|closed unexpectedly|transfer closed|partial file|stalled|etimedout|timed?\s*out|timeout|epipe|broken pipe|eai_again|temporary failure in name resolution|could not resolve host|dns.*(temp|fail|timeout)|econnaborted|abort(ed)?|network error|fetch failed|empty reply|recv failure|send failure|exit (?:18|28|52|55|56)/i;

const FALLBACK_EXTRA_ERROR_CODES = new Set([
  "ECONNREFUSED",
  "ENOTFOUND",
  "ERR_TLS_CERT_ALTNAME_INVALID",
  "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
  "DEPTH_ZERO_SELF_SIGNED_CERT",
  "SELF_SIGNED_CERT_IN_CHAIN",
  "CERT_HAS_EXPIRED",
  "ConnectionRefused",
  "FailedToOpenSocket",
  "UnableToConnect",
]);

const FALLBACK_EXTRA_MESSAGE_RE =
  /econnrefused|connection refused|unable to connect|failed to connect|could not connect|tls|ssl|certificate|handshake|proxy|socks|tunnel|enotfound|getaddrinfo|socket|curl failed/i;

export function isRetryableHttpStatus(status: number): boolean {
  return RETRYABLE_HTTP_STATUSES.has(status);
}

export function isTimeoutError(error: unknown): boolean {
  if (error instanceof UpdateSecurityError) {
    return false;
  }
  for (const item of collectErrorChain(error)) {
    if (item.name === "TimeoutError" || item.name === "AbortError") {
      return true;
    }
    if (item.code.toUpperCase() === "ETIMEDOUT") {
      return true;
    }
    if (/timed?\s*out|timeout|etimedout/i.test(item.message)) {
      return true;
    }
  }
  return false;
}

export function isRetryableTransportError(error: unknown): boolean {
  if (error instanceof UpdateSecurityError) {
    return false;
  }
  for (const item of collectErrorChain(error)) {
    if (item.name === "TimeoutError" || item.name === "AbortError") {
      return true;
    }
    if (item.code && RETRYABLE_ERROR_CODES.has(item.code.toUpperCase())) {
      return true;
    }
    if (RETRYABLE_ERROR_MESSAGE_RE.test(item.message)) {
      return true;
    }
  }
  return false;
}

export function isCurlFallbackEligibleError(error: unknown): boolean {
  if (error instanceof UpdateSecurityError) {
    return false;
  }
  if (isRetryableTransportError(error)) {
    return true;
  }
  for (const item of collectErrorChain(error)) {
    if (item.code && (FALLBACK_EXTRA_ERROR_CODES.has(item.code) || FALLBACK_EXTRA_ERROR_CODES.has(item.code.toUpperCase()))) {
      return true;
    }
    if (FALLBACK_EXTRA_MESSAGE_RE.test(item.message)) {
      return true;
    }
  }
  return false;
}

function defaultRetryDelayMs(retryIndex: number): number {
  const base = 250 * 2 ** retryIndex;
  const jitter = Math.floor(Math.random() * 150);
  return base + jitter;
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

// ---------------------------------------------------------------------------
// Safe `/usr/bin/curl` single-hop fallback (no `-L`, strict `--proto`, argv only)
// ---------------------------------------------------------------------------

export function findExecutableCurl(preferredPath?: string): string | null {
  const candidates = preferredPath ? [preferredPath] : CURL_CANDIDATE_PATHS;
  for (const candidate of candidates) {
    try {
      accessSync(candidate, fsConstants.X_OK);
      return candidate;
    } catch {
      // try next
    }
  }
  return null;
}

function formatCurlSeconds(seconds: number): string {
  return Number(Math.max(0.05, seconds).toFixed(3)).toString();
}

function escapeCurlConfigString(value: string): string {
  return value.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
}

function sanitizeCurlEnv(env?: Record<string, string | undefined>): Record<string, string> {
  const source = env ?? process.env;
  const clean: Record<string, string> = {};
  const stripSet = new Set<string>(PROXY_ENV_KEYS_TO_STRIP);
  for (const [key, val] of Object.entries(source)) {
    if (val !== undefined && !stripSet.has(key)) {
      clean[key] = val;
    }
  }
  return clean;
}

export function buildCurlArgv(params: {
  readonly curlBin: string;
  readonly url: URL;
  readonly headers: Record<string, string>;
  readonly timeoutMs: number;
  readonly proxyUrl: string | null;
  readonly headerFile: string;
  readonly bodyFile: string;
}): { readonly argv: string[]; readonly stdinConfig: string | null } {
  const isLoopback = LOOPBACK_HOSTS.has(params.url.hostname.toLowerCase());
  const protoValue = params.url.protocol === "http:" && isLoopback ? "=http,https" : "=https";

  const maxTimeSec = Math.max(0.05, params.timeoutMs / 1000);
  const connectTimeoutSec = Math.min(maxTimeSec, Math.max(0.05, Math.min(maxTimeSec, 10)));

  const argv: string[] = [
    params.curlBin,
    "-q",
    "--silent",
    "--show-error",
    "--proto",
    protoValue,
    "--connect-timeout",
    formatCurlSeconds(connectTimeoutSec),
    "--max-time",
    formatCurlSeconds(maxTimeSec),
    "--dump-header",
    params.headerFile,
    "--output",
    params.bodyFile,
  ];

  const stdinConfigLines: string[] = [];

  if (params.proxyUrl) {
    const validatedProxy = validateProxyUrl(params.proxyUrl);
    if (!validatedProxy) {
      throw new UpdateSecurityError(`Refusing invalid proxy URL "${params.proxyUrl}".`);
    }
    stdinConfigLines.push(`proxy = "${escapeCurlConfigString(validatedProxy)}"`);
  } else {
    argv.push("--noproxy", "*");
  }

  for (const [name, value] of Object.entries(params.headers)) {
    if (name.length === 0 || HEADER_NAME_INVALID_RE.test(name) || HEADER_VALUE_CTL_RE.test(value)) {
      throw new UpdateSecurityError(`Invalid HTTP header "${name}" contains control characters.`);
    }
    const lower = name.toLowerCase();
    if (lower === "authorization" || lower === "proxy-authorization") {
      stdinConfigLines.push(`header = "${escapeCurlConfigString(`${name}: ${value}`)}"`);
    } else {
      argv.push("-H", `${name}: ${value}`);
    }
  }

  if (stdinConfigLines.length > 0) {
    argv.push("--config", "-");
  }

  argv.push("--", params.url.href);
  return {
    argv,
    stdinConfig: stdinConfigLines.length > 0 ? `${stdinConfigLines.join("\n")}\n` : null,
  };
}

export function parseCurlHeaderDump(rawHeaders: string): {
  readonly status: number;
  readonly statusText: string;
  readonly headers: Headers;
} {
  const blocks = rawHeaders.split(/\r?\n\r?\n/);
  let matchedBlock: { status: number; statusText: string; lines: string[] } | null = null;

  for (const block of blocks) {
    const lines = block
      .split(/\r?\n/)
      .map((line) => line.trimEnd())
      .filter((line) => line.length > 0);
    if (lines.length === 0) {
      continue;
    }
    const statusMatch = /^HTTP\/\d(?:\.\d)?\s+(\d{3})(?:\s+(.*))?$/i.exec(lines[0]!);
    if (!statusMatch) {
      continue;
    }
    const status = Number.parseInt(statusMatch[1]!, 10);
    if (!Number.isInteger(status) || status < 100 || status > 599) {
      continue;
    }
    matchedBlock = {
      status,
      statusText: (statusMatch[2] ?? "").trim(),
      lines: lines.slice(1),
    };
  }

  if (!matchedBlock || matchedBlock.status < 200) {
    throw new Error(
      matchedBlock
        ? `curl returned non-final HTTP status ${matchedBlock.status}.`
        : "curl did not return a valid HTTP response status line.",
    );
  }

  const headers = new Headers();
  for (const line of matchedBlock.lines) {
    const colonIdx = line.indexOf(":");
    if (colonIdx <= 0) {
      continue;
    }
    const name = line.slice(0, colonIdx).trim();
    const value = line.slice(colonIdx + 1).trim();
    if (name.length > 0) {
      try {
        headers.append(name, value);
      } catch {
        // Ignore non-standard response headers
      }
    }
  }

  return {
    status: matchedBlock.status,
    statusText: matchedBlock.statusText,
    headers,
  };
}

/**
 * Performs a single HTTP/HTTPS request using `/usr/bin/curl` without auto-redirects (`-L`).
 * Always cleans up its temporary header/body files in `finally`.
 */
export async function fetchSingleHopWithCurl(req: CurlSingleHopRequest): Promise<Response> {
  const curlBin = findExecutableCurl(req.curlBinaryPath);
  if (!curlBin) {
    throw new Error("curl fallback unavailable: /usr/bin/curl is not executable.");
  }

  const tmpDir = mkdtempSync(join(tmpdir(), "huma-update-curl-"));
  const headerFile = join(tmpDir, "headers.txt");
  const bodyFile = join(tmpDir, "body.bin");
  let killTimer: ReturnType<typeof setTimeout> | undefined;

  try {
    const { argv, stdinConfig } = buildCurlArgv({
      curlBin,
      url: req.url,
      headers: req.headers,
      timeoutMs: req.timeoutMs,
      proxyUrl: req.proxyUrl,
      headerFile,
      bodyFile,
    });

    const proc = Bun.spawn(argv, {
      stdin: stdinConfig !== null ? new TextEncoder().encode(stdinConfig) : "ignore",
      stdout: "ignore",
      stderr: "pipe",
      env: sanitizeCurlEnv(req.env),
    });

    killTimer = setTimeout(() => {
      try {
        proc.kill();
      } catch {
        // ignore if already exited
      }
    }, Math.ceil(req.timeoutMs) + 2_000);

    const [stderrText, exitCode] = await Promise.all([
      new Response(proc.stderr).text(),
      proc.exited,
    ]);

    if (exitCode !== 0) {
      const detail = stderrText.trim();
      if (exitCode === 28) {
        throw new Error(`curl request timed out (exit 28)${detail ? `: ${detail}` : ""}`);
      }
      throw new Error(`curl failed (exit ${exitCode})${detail ? `: ${detail}` : ""}`);
    }

    const rawHeaders = existsSync(headerFile) ? readFileSync(headerFile, "utf-8") : "";
    const parsed = parseCurlHeaderDump(rawHeaders);

    if (NULL_BODY_STATUSES.has(parsed.status)) {
      return new Response(null, {
        status: parsed.status,
        statusText: parsed.statusText,
        headers: parsed.headers,
      });
    }

    const bodyBytes = existsSync(bodyFile) ? new Uint8Array(readFileSync(bodyFile)) : new Uint8Array(0);
    return new Response(bodyBytes, {
      status: parsed.status,
      statusText: parsed.statusText,
      headers: parsed.headers,
    });
  } finally {
    if (killTimer !== undefined) {
      clearTimeout(killTimer);
    }
    try {
      rmSync(tmpDir, { recursive: true, force: true });
    } catch {
      // ignore temp cleanup failure
    }
  }
}

// ---------------------------------------------------------------------------
// Unified resilient fetch with manual redirect enforcement
// ---------------------------------------------------------------------------

function stripAuthorizationHeaders(headers: Record<string, string>): void {
  for (const key of Object.keys(headers)) {
    const lower = key.toLowerCase();
    if (lower === "authorization" || lower === "proxy-authorization") {
      delete headers[key];
    }
  }
}

export function hasAmbientProxyEnv(
  procEnv: Record<string, string | undefined> = process.env,
): boolean {
  for (const key of AMBIENT_PROXY_ENV_KEYS) {
    const value = procEnv[key];
    if (typeof value === "string" && value.trim().length > 0) {
      return true;
    }
  }
  return false;
}

function validateRedirectResponseUrl(
  requestUrl: URL,
  responseUrl: string | undefined,
  label: string,
  validateUrl: (urlString: string, label: string) => URL,
): void {
  if (!responseUrl || responseUrl.trim().length === 0) {
    return;
  }
  let finalUrl: URL;
  try {
    finalUrl = validateUrl(responseUrl, `redirected ${label}`);
  } catch (err) {
    throw new UpdateSecurityError(errorMessage(err));
  }
  if (requestUrl.protocol === "https:" && finalUrl.protocol !== "https:") {
    throw new UpdateSecurityError(
      `Refusing protocol downgrade on ${label} redirect from ${requestUrl.href} to ${finalUrl.href}.`,
    );
  }
}

function cloneCleanHeaders(source: Headers): Headers {
  const out = new Headers();
  source.forEach((value, key) => {
    const lower = key.toLowerCase();
    if (lower === "content-encoding" || lower === "content-length") {
      return;
    }
    out.append(key, value);
  });
  return out;
}

function formatFetchFailure(
  label: string,
  url: URL,
  detail: string,
  hint?: string,
  includeHint: boolean = false,
): Error {
  const base = `Failed to fetch ${label} from ${url.href}: ${detail}`;
  if (includeHint && hint && hint.trim().length > 0) {
    return new Error(`${base}\n${hint.trim()}`);
  }
  return new Error(base);
}

/**
 * Fetches a URL with:
 * - Proxy resolution (env vars -> macOS `scutil --proxy` with `ExceptionsList`, always bypassing loopback)
 * - Transient error / HTTP 502/503/504 retries with jittered backoff (disabled when timeoutMs <= 2500)
 * - Safe `/usr/bin/curl` fallback for SOCKS proxies or failed Bun `fetch()` transport/TLS/proxy/timeout errors
 * - Strict manual redirect validation (no `-L`, MAX_REDIRECTS=5, HTTPS downgrade rejection, cross-origin Authorization stripping)
 * - Never hijacks a caller-supplied test `fetchImpl` mock.
 */
export async function resilientFetchWithRedirects(
  urlString: string,
  options: ResilientFetchOptions,
): Promise<Response> {
  let currentUrl = options.validateUrl(urlString, options.label);
  const hopHeaders: Record<string, string> = { ...options.headers };

  const isDefaultFetch = !options.fetchImpl || options.fetchImpl === globalThis.fetch;
  const fetchFn = options.fetchImpl ?? globalThis.fetch;
  const allowCurlFallback = options.allowCurlFallback ?? isDefaultFetch;
  const curlRunner: CurlSingleHopRunner = options.curlRunner ?? fetchSingleHopWithCurl;
  const curlAvailable =
    allowCurlFallback &&
    (options.curlRunner !== undefined || findExecutableCurl(options.curlBinaryPath) !== null);

  const maxRetries = options.timeoutMs > FAST_CHECK_NO_RETRY_THRESHOLD_MS ? DEFAULT_MAX_RETRIES : 0;
  const getRetryDelay = options.retryDelayMs ?? defaultRetryDelayMs;

  let preferCurl = false;

  const runCurlWithRetry = async (
    targetUrl: URL,
    proxyUrl: string | null,
    curlTimeoutMs: number,
    curlMaxRetries: number,
  ): Promise<Response> => {
    let lastErr: unknown;
    for (let attempt = 0; attempt <= curlMaxRetries; attempt += 1) {
      try {
        const res = await curlRunner({
          url: targetUrl,
          headers: hopHeaders,
          timeoutMs: curlTimeoutMs,
          proxyUrl,
          env: options.env,
          curlBinaryPath: options.curlBinaryPath,
        });
        if (isRetryableHttpStatus(res.status) && attempt < curlMaxRetries) {
          await res.body?.cancel().catch(() => {});
          await Bun.sleep(getRetryDelay(attempt));
          continue;
        }
        return res;
      } catch (err: unknown) {
        if (err instanceof UpdateSecurityError) {
          throw err;
        }
        lastErr = err;
        if (isRetryableTransportError(err) && attempt < curlMaxRetries) {
          await Bun.sleep(getRetryDelay(attempt));
          continue;
        }
        throw err;
      }
    }
    throw lastErr;
  };

  for (let redirects = 0; redirects <= MAX_REDIRECTS; redirects += 1) {
    const hopStartedAt = Date.now();
    const resolvedProxy =
      isDefaultFetch || allowCurlFallback
        ? resolveProxyForUrl(currentUrl, {
            env: options.env,
            updateProxy: options.updateProxy,
            platform: options.platform,
            scutilConfig: options.scutilConfig,
            readSystemProxy: options.readSystemProxy,
          })
        : null;

    const proxyIsSocks = resolvedProxy !== null && isSocksProxyProtocol(resolvedProxy.protocol);
    if (proxyIsSocks && !curlAvailable && allowCurlFallback) {
      throw formatFetchFailure(
        options.label,
        currentUrl,
        `SOCKS proxy (${resolvedProxy.protocol}) requires an executable curl binary at /usr/bin/curl`,
        options.networkErrorHint,
        true,
      );
    }

    const mustBypassAmbientProxyViaCurl =
      isDefaultFetch && resolvedProxy === null && hasAmbientProxyEnv(options.ambientEnv);

    const useCurlDirectly =
      curlAvailable && (preferCurl || proxyIsSocks || mustBypassAmbientProxyViaCurl);

    let response: Response;

    if (useCurlDirectly) {
      try {
        response = await runCurlWithRetry(
          currentUrl,
          resolvedProxy?.url ?? null,
          options.timeoutMs,
          maxRetries,
        );
        validateRedirectResponseUrl(currentUrl, response.url, options.label, options.validateUrl);
      } catch (err: unknown) {
        if (err instanceof UpdateSecurityError) {
          throw err;
        }
        throw formatFetchFailure(
          options.label,
          currentUrl,
          errorMessage(err),
          options.networkErrorHint,
          isCurlFallbackEligibleError(err),
        );
      }
    } else {
      let fetchResponse: Response | null = null;
      let lastFetchError: unknown = null;

      for (let attempt = 0; attempt <= maxRetries; attempt += 1) {
        const attemptStartedAt = Date.now();
        try {
          const init: RequestInit & { proxy?: string } = {
            headers: hopHeaders,
            redirect: "manual",
            signal: AbortSignal.timeout(options.timeoutMs),
          };
          if (isDefaultFetch && resolvedProxy && !proxyIsSocks) {
            init.proxy = resolvedProxy.url;
          }

          const rawRes = await fetchFn(currentUrl.href, init);
          validateRedirectResponseUrl(currentUrl, rawRes.url, options.label, options.validateUrl);

          if (REDIRECT_STATUSES.has(rawRes.status)) {
            fetchResponse = rawRes;
            break;
          }

          if (isRetryableHttpStatus(rawRes.status) && attempt < maxRetries) {
            await rawRes.body?.cancel().catch(() => {});
            await Bun.sleep(getRetryDelay(attempt));
            continue;
          }

          if (NULL_BODY_STATUSES.has(rawRes.status)) {
            fetchResponse = new Response(null, {
              status: rawRes.status,
              statusText: rawRes.statusText,
              headers: rawRes.headers,
            });
            break;
          }

          // Buffer the body inside the retry/fallback boundary so mid-stream socket resets are retried.
          const bodyBytes = new Uint8Array(await rawRes.arrayBuffer());
          fetchResponse = new Response(bodyBytes, {
            status: rawRes.status,
            statusText: rawRes.statusText,
            headers: cloneCleanHeaders(rawRes.headers),
          });
          break;
        } catch (err: unknown) {
          if (err instanceof UpdateSecurityError) {
            throw err;
          }
          lastFetchError = err;
          const attemptElapsedMs = Date.now() - attemptStartedAt;

          // If Bun fetch stalled for a long timeout on a real network call and curl fallback is available,
          // proceed directly to curl fallback instead of blocking on multiple full timeouts.
          if (
            isDefaultFetch &&
            curlAvailable &&
            isTimeoutError(err) &&
            attemptElapsedMs >= Math.min(options.timeoutMs * 0.7, 5_000)
          ) {
            break;
          }

          if (isRetryableTransportError(err) && attempt < maxRetries) {
            await Bun.sleep(getRetryDelay(attempt));
            continue;
          }
          break;
        }
      }

      if (fetchResponse !== null) {
        response = fetchResponse;
      } else if (curlAvailable && isCurlFallbackEligibleError(lastFetchError)) {
        const isFastCheck = options.timeoutMs <= FAST_CHECK_NO_RETRY_THRESHOLD_MS;
        const remainingFastMs = options.timeoutMs - (Date.now() - hopStartedAt);
        if (isFastCheck && remainingFastMs < 100) {
          throw formatFetchFailure(
            options.label,
            currentUrl,
            errorMessage(lastFetchError),
            options.networkErrorHint,
            true,
          );
        }

        const curlTimeoutMs = isFastCheck ? remainingFastMs : options.timeoutMs;
        const curlRetries = maxRetries > 0 ? 1 : 0;
        try {
          response = await runCurlWithRetry(
            currentUrl,
            resolvedProxy?.url ?? null,
            curlTimeoutMs,
            curlRetries,
          );
          validateRedirectResponseUrl(currentUrl, response.url, options.label, options.validateUrl);
          preferCurl = true;
        } catch (curlErr: unknown) {
          if (curlErr instanceof UpdateSecurityError) {
            throw curlErr;
          }
          const combinedDetail = `${errorMessage(lastFetchError)} (curl fallback failed: ${errorMessage(curlErr)})`;
          throw formatFetchFailure(
            options.label,
            currentUrl,
            combinedDetail,
            options.networkErrorHint,
            true,
          );
        }
      } else {
        throw formatFetchFailure(
          options.label,
          currentUrl,
          errorMessage(lastFetchError),
          options.networkErrorHint,
          isCurlFallbackEligibleError(lastFetchError),
        );
      }
    }

    if (REDIRECT_STATUSES.has(response.status)) {
      const location = response.headers.get("location");
      await response.body?.cancel().catch(() => {});
      if (!location) {
        return response;
      }
      if (redirects >= MAX_REDIRECTS) {
        throw new UpdateSecurityError(
          `Too many redirects while fetching ${options.label} from ${urlString}.`,
        );
      }
      let nextUrl: URL;
      try {
        nextUrl = new URL(location, currentUrl);
      } catch {
        throw new UpdateSecurityError(
          `Invalid redirect location "${location}" while fetching ${options.label}.`,
        );
      }
      options.validateUrl(nextUrl.href, `redirected ${options.label}`);
      if (currentUrl.protocol === "https:" && nextUrl.protocol !== "https:") {
        throw new UpdateSecurityError(
          `Refusing protocol downgrade on ${options.label} redirect from ${currentUrl.href} to ${nextUrl.href}.`,
        );
      }
      if (nextUrl.origin !== currentUrl.origin) {
        stripAuthorizationHeaders(hopHeaders);
      }
      currentUrl = nextUrl;
      continue;
    }

    return response;
  }

  throw new UpdateSecurityError(`Too many redirects while fetching ${options.label} from ${urlString}.`);
}

// ---------------------------------------------------------------------------
// Magpie-style resilient download: idle stall watchdog, HTTP Range resume & mirror failover
// ---------------------------------------------------------------------------

class NonRetryableHttpDownloadError extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.name = "NonRetryableHttpDownloadError";
    this.status = status;
  }
}

function defaultDownloadResumeDelayMs(retryIndex: number): number {
  const base = DOWNLOAD_RESUME_BACKOFF_MS[Math.min(retryIndex, DOWNLOAD_RESUME_BACKOFF_MS.length - 1)]!;
  const jitter = Math.floor(Math.random() * Math.min(500, Math.floor(base * 0.15)));
  return base + jitter;
}

function concatUint8Arrays(chunks: readonly Uint8Array[], totalLength: number): Uint8Array {
  const out = new Uint8Array(totalLength);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

function parseContentLength(headers: Headers): number | null {
  const raw = headers.get("content-length");
  if (!raw || !/^\d+$/.test(raw.trim())) {
    return null;
  }
  const n = Number.parseInt(raw.trim(), 10);
  return Number.isSafeInteger(n) && n >= 0 ? n : null;
}

function parseContentRange(headers: Headers): { start: number; end: number; total: number | null } | null {
  const raw = headers.get("content-range");
  if (!raw) {
    return null;
  }
  const match = /^bytes\s+(\d+)-(\d+)\/(\d+|\*)$/i.exec(raw.trim());
  if (!match) {
    return null;
  }
  const start = Number.parseInt(match[1]!, 10);
  const end = Number.parseInt(match[2]!, 10);
  const total = match[3] === "*" ? null : Number.parseInt(match[3]!, 10);
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || end < start) {
    return null;
  }
  if (total !== null && (!Number.isSafeInteger(total) || total <= end)) {
    return null;
  }
  return { start, end, total };
}

function extractStrongEtag(headers: Headers): string | null {
  const raw = headers.get("etag")?.trim();
  if (!raw || raw.startsWith("W/") || raw.startsWith("w/")) {
    return null;
  }
  return raw;
}

interface CurlStreamHopResult {
  readonly status: number;
  readonly headers: Headers;
  readonly bodyBytes: Uint8Array;
  readonly error?: Error;
}

function buildCurlStreamingDownloadArgv(params: {
  readonly curlBin: string;
  readonly url: URL;
  readonly headers: Record<string, string>;
  readonly idleTimeoutMs: number;
  readonly connectTimeoutMs: number;
  readonly proxyUrl: string | null;
  readonly headerFile: string;
  readonly bodyFile: string;
}): { readonly argv: string[]; readonly stdinConfig: string | null } {
  const isLoopback = LOOPBACK_HOSTS.has(params.url.hostname.toLowerCase());
  const protoValue = params.url.protocol === "http:" && isLoopback ? "=http,https" : "=https";
  const connectSec = Math.max(0.1, Math.min(params.connectTimeoutMs, params.idleTimeoutMs) / 1000);
  const speedTimeSec = Math.max(1, Math.ceil(params.idleTimeoutMs / 1000));

  const argv: string[] = [
    params.curlBin,
    "-q",
    "--silent",
    "--show-error",
    "--proto",
    protoValue,
    "--connect-timeout",
    formatCurlSeconds(connectSec),
    "--speed-time",
    String(speedTimeSec),
    "--speed-limit",
    "1",
    "--dump-header",
    params.headerFile,
    "--output",
    params.bodyFile,
  ];

  const stdinConfigLines: string[] = [];
  if (params.proxyUrl) {
    const validatedProxy = validateProxyUrl(params.proxyUrl);
    if (!validatedProxy) {
      throw new UpdateSecurityError(`Refusing invalid proxy URL "${params.proxyUrl}".`);
    }
    stdinConfigLines.push(`proxy = "${escapeCurlConfigString(validatedProxy)}"`);
  } else {
    argv.push("--noproxy", "*");
  }

  for (const [name, value] of Object.entries(params.headers)) {
    if (name.length === 0 || HEADER_NAME_INVALID_RE.test(name) || HEADER_VALUE_CTL_RE.test(value)) {
      throw new UpdateSecurityError(`Invalid HTTP header "${name}" contains control characters.`);
    }
    const lower = name.toLowerCase();
    if (lower === "authorization" || lower === "proxy-authorization") {
      stdinConfigLines.push(`header = "${escapeCurlConfigString(`${name}: ${value}`)}"`);
    } else {
      argv.push("-H", `${name}: ${value}`);
    }
  }

  if (stdinConfigLines.length > 0) {
    argv.push("--config", "-");
  }

  argv.push("--", params.url.href);
  return {
    argv,
    stdinConfig: stdinConfigLines.length > 0 ? `${stdinConfigLines.join("\n")}\n` : null,
  };
}

async function runCurlDownloadHop(params: {
  readonly curlBin: string;
  readonly url: URL;
  readonly headers: Record<string, string>;
  readonly idleTimeoutMs: number;
  readonly connectTimeoutMs: number;
  readonly proxyUrl: string | null;
  readonly env?: Record<string, string | undefined>;
  readonly baseOffset: number;
  readonly knownTotalBytes: number | null;
  readonly onProgress?: (receivedBytes: number, totalBytes: number | null) => void;
}): Promise<CurlStreamHopResult> {
  const tmpDir = mkdtempSync(join(tmpdir(), "huma-update-curl-"));
  const headerFile = join(tmpDir, "headers.txt");
  const bodyFile = join(tmpDir, "body.bin");
  let pollTimer: ReturnType<typeof setInterval> | undefined;

  try {
    const { argv, stdinConfig } = buildCurlStreamingDownloadArgv({
      curlBin: params.curlBin,
      url: params.url,
      headers: params.headers,
      idleTimeoutMs: params.idleTimeoutMs,
      connectTimeoutMs: params.connectTimeoutMs,
      proxyUrl: params.proxyUrl,
      headerFile,
      bodyFile,
    });

    const proc = Bun.spawn(argv, {
      stdin: stdinConfig !== null ? new TextEncoder().encode(stdinConfig) : "ignore",
      stdout: "ignore",
      stderr: "pipe",
      env: sanitizeCurlEnv(params.env),
    });

    let lastFileSize = 0;
    let lastActivityAt = Date.now();
    let stalled = false;
    let dynamicTotalBytes = params.knownTotalBytes;
    let effectiveBaseOffset = params.baseOffset;
    let finalizedHeaderProgress = false;
    const pollIntervalMs = Math.min(100, Math.max(20, Math.floor(params.idleTimeoutMs / 4)));

    pollTimer = setInterval(() => {
      try {
        if (!finalizedHeaderProgress && existsSync(headerFile)) {
          const parsedSoFar = parseCurlHeaderDump(readFileSync(headerFile, "utf-8"));
          if (parsedSoFar.status === 200) {
            effectiveBaseOffset = 0;
          } else if (parsedSoFar.status === 206) {
            effectiveBaseOffset = params.baseOffset;
          }
          if (dynamicTotalBytes === null) {
            const rangeInfo = parseContentRange(parsedSoFar.headers);
            if (rangeInfo?.total !== null && rangeInfo?.total !== undefined) {
              dynamicTotalBytes = rangeInfo.total;
            } else if (parsedSoFar.status === 200) {
              const cl = parseContentLength(parsedSoFar.headers);
              if (cl !== null && cl > 0) {
                dynamicTotalBytes = cl;
              }
            }
          }
          if (lastFileSize > 0) {
            finalizedHeaderProgress = true;
          }
        }
      } catch {
        // headers may still be incomplete while streaming
      }

      try {
        if (existsSync(bodyFile)) {
          const currentSize = statSync(bodyFile).size;
          if (currentSize > lastFileSize) {
            lastFileSize = currentSize;
            lastActivityAt = Date.now();
            params.onProgress?.(effectiveBaseOffset + currentSize, dynamicTotalBytes);
          }
        }
      } catch {
        // ignore transient stat error
      }

      if (Date.now() - lastActivityAt >= params.idleTimeoutMs) {
        stalled = true;
        try {
          proc.kill();
        } catch {
          // ignore
        }
      }
    }, pollIntervalMs);

    const [stderrText, exitCode] = await Promise.all([
      new Response(proc.stderr).text(),
      proc.exited,
    ]);

    if (pollTimer !== undefined) {
      clearInterval(pollTimer);
      pollTimer = undefined;
    }

    const bodyBytes = existsSync(bodyFile) ? new Uint8Array(readFileSync(bodyFile)) : new Uint8Array(0);
    let parsedHeaders: { status: number; statusText: string; headers: Headers } | null = null;
    if (existsSync(headerFile)) {
      try {
        parsedHeaders = parseCurlHeaderDump(readFileSync(headerFile, "utf-8"));
      } catch {
        parsedHeaders = null;
      }
    }

    if (exitCode !== 0) {
      const detail = stderrText.trim();
      const err =
        stalled || exitCode === 28
          ? new Error(`Download stalled (idle timeout after ${params.idleTimeoutMs}ms)${detail ? `: ${detail}` : ""}`)
          : new Error(`curl failed (exit ${exitCode})${detail ? `: ${detail}` : ""}`);

      if (parsedHeaders && (parsedHeaders.status === 200 || parsedHeaders.status === 206) && bodyBytes.byteLength > 0) {
        return {
          status: parsedHeaders.status,
          headers: parsedHeaders.headers,
          bodyBytes,
          error: err,
        };
      }
      throw err;
    }

    if (!parsedHeaders) {
      throw new Error("curl did not return a valid HTTP response status line.");
    }

    return {
      status: parsedHeaders.status,
      headers: parsedHeaders.headers,
      bodyBytes,
    };
  } finally {
    if (pollTimer !== undefined) {
      clearInterval(pollTimer);
    }
    try {
      rmSync(tmpDir, { recursive: true, force: true });
    } catch {
      // ignore temp cleanup error
    }
  }
}

async function downloadSingleUrlWithResume(
  urlString: string,
  options: ResilientDownloadOptions,
  maxResumeRetries: number,
  stripSensitiveHeaders: boolean,
): Promise<Uint8Array> {
  options.validateUrl(urlString, options.label);

  const idleTimeoutMs = Math.max(50, options.idleTimeoutMs ?? DEFAULT_DOWNLOAD_IDLE_STALL_MS);
  const connectTimeoutMs = Math.max(50, options.connectTimeoutMs ?? DEFAULT_DOWNLOAD_CONNECT_TIMEOUT_MS);
  const isDefaultFetch = !options.fetchImpl || options.fetchImpl === globalThis.fetch;
  const fetchFn = options.fetchImpl ?? globalThis.fetch;
  const allowCurlFallback = options.allowCurlFallback ?? isDefaultFetch;
  const curlBin = allowCurlFallback ? findExecutableCurl(options.curlBinaryPath) : null;
  const getRetryDelay = options.retryDelayMs ?? defaultDownloadResumeDelayMs;

  let chunks: Uint8Array[] = [];
  let receivedBytes = 0;
  let totalBytes: number | null =
    options.expectedSize !== undefined && options.expectedSize > 0 ? options.expectedSize : null;
  let expectedWireTotalBytes: number | null = null;
  let etag: string | null = null;
  let preferCurl = false;
  let fullRestartCount = 0;
  let lastError: unknown = null;

  const resetAccumulator = (): void => {
    chunks = [];
    receivedBytes = 0;
    expectedWireTotalBytes = null;
    etag = null;
    options.onResetProgress?.();
  };

  for (let attempt = 0; attempt <= maxResumeRetries; attempt += 1) {
    let currentUrl = options.validateUrl(urlString, options.label);
    const hopHeaders: Record<string, string> = { ...options.headers };
    if (stripSensitiveHeaders) {
      stripAuthorizationHeaders(hopHeaders);
    }
    if (!Object.keys(hopHeaders).some((k) => k.toLowerCase() === "accept-encoding")) {
      hopHeaders["Accept-Encoding"] = "identity";
    }
    if (receivedBytes > 0) {
      hopHeaders.Range = `bytes=${receivedBytes}-`;
      if (etag) {
        hopHeaders["If-Range"] = etag;
      }
    }

    try {
      let restartFullFromZero = false;

      for (let redirects = 0; redirects <= MAX_REDIRECTS; redirects += 1) {
        const resolvedProxy =
          isDefaultFetch || allowCurlFallback
            ? resolveProxyForUrl(currentUrl, {
                env: options.env,
                updateProxy: options.updateProxy,
                platform: options.platform,
                scutilConfig: options.scutilConfig,
                readSystemProxy: options.readSystemProxy,
              })
            : null;

        const proxyIsSocks = resolvedProxy !== null && isSocksProxyProtocol(resolvedProxy.protocol);
        if (proxyIsSocks && !curlBin && allowCurlFallback) {
          throw formatFetchFailure(
            options.label,
            currentUrl,
            `SOCKS proxy (${resolvedProxy.protocol}) requires an executable curl binary at /usr/bin/curl`,
            options.networkErrorHint,
            true,
          );
        }

        const mustBypassAmbientProxyViaCurl =
          isDefaultFetch && resolvedProxy === null && hasAmbientProxyEnv(options.ambientEnv);

        const useCurl = Boolean(curlBin) && (preferCurl || proxyIsSocks || mustBypassAmbientProxyViaCurl);

        let status: number;
        let headers: Headers;
        let curlResult: CurlStreamHopResult | null = null;
        let fetchRes: Response | null = null;
        let idleTimer: ReturnType<typeof setTimeout> | undefined;
        let controller: AbortController | null = null;
        let activeReader: { cancel: (reason?: unknown) => Promise<void> } | null = null;
        let stalledError: Error | null = null;

        const armIdleTimer = (): void => {
          if (idleTimer !== undefined) {
            clearTimeout(idleTimer);
          }
          idleTimer = setTimeout(() => {
            const err = new Error(`Download stalled (idle timeout after ${idleTimeoutMs}ms)`);
            stalledError = err;
            controller?.abort(err);
            void activeReader?.cancel(err).catch(() => {});
          }, idleTimeoutMs);
        };

        try {
          if (useCurl && curlBin) {
            curlResult = await runCurlDownloadHop({
              curlBin,
              url: currentUrl,
              headers: hopHeaders,
              idleTimeoutMs,
              connectTimeoutMs,
              proxyUrl: resolvedProxy?.url ?? null,
              env: options.env,
              baseOffset: receivedBytes,
              knownTotalBytes: totalBytes,
              onProgress: options.onProgress,
            });
            status = curlResult.status;
            headers = curlResult.headers;
          } else {
            controller = new AbortController();
            armIdleTimer();

            const requestHeaders: Record<string, string> = isDefaultFetch
              ? { ...hopHeaders, Connection: "close" }
              : hopHeaders;
            const init: RequestInit & { proxy?: string } = {
              headers: requestHeaders,
              redirect: "manual",
              signal: controller.signal,
            };
            if (isDefaultFetch && resolvedProxy && !proxyIsSocks) {
              init.proxy = resolvedProxy.url;
            }

            fetchRes = await fetchFn(currentUrl.href, init);
            armIdleTimer();
            validateRedirectResponseUrl(currentUrl, fetchRes.url, options.label, options.validateUrl);
            status = fetchRes.status;
            headers = fetchRes.headers;
          }

          if (REDIRECT_STATUSES.has(status)) {
            const location = headers.get("location");
            await fetchRes?.body?.cancel().catch(() => {});
            if (!location) {
              throw new NonRetryableHttpDownloadError(status, `Failed to download ${urlString}: HTTP ${status}.`);
            }
            if (redirects >= MAX_REDIRECTS) {
              throw new UpdateSecurityError(
                `Too many redirects while fetching ${options.label} from ${urlString}.`,
              );
            }
            let nextUrl: URL;
            try {
              nextUrl = new URL(location, currentUrl);
            } catch {
              throw new UpdateSecurityError(
                `Invalid redirect location "${location}" while fetching ${options.label}.`,
              );
            }
            try {
              options.validateUrl(nextUrl.href, `redirected ${options.label}`);
            } catch (err) {
              throw new UpdateSecurityError(errorMessage(err));
            }
            if (currentUrl.protocol === "https:" && nextUrl.protocol !== "https:") {
              throw new UpdateSecurityError(
                `Refusing protocol downgrade on ${options.label} redirect from ${currentUrl.href} to ${nextUrl.href}.`,
              );
            }
            if (nextUrl.origin !== currentUrl.origin) {
              stripAuthorizationHeaders(hopHeaders);
            }
            currentUrl = nextUrl;
            continue;
          }

          if (status === 416) {
            await fetchRes?.body?.cancel().catch(() => {});
            if (receivedBytes > 0 && fullRestartCount < 2) {
              fullRestartCount += 1;
              resetAccumulator();
              restartFullFromZero = true;
              break;
            }
            throw new NonRetryableHttpDownloadError(416, `Failed to download ${urlString}: HTTP 416.`);
          }

          if (isRetryableHttpStatus(status)) {
            await fetchRes?.body?.cancel().catch(() => {});
            throw new Error(`HTTP ${status} while downloading ${currentUrl.href} (transient server error)`);
          }

          if (status < 200 || status >= 300) {
            await fetchRes?.body?.cancel().catch(() => {});
            throw new NonRetryableHttpDownloadError(status, `Failed to download ${urlString}: HTTP ${status}.`);
          }

          // Validate 206 Partial Content vs 200 OK full body
          if (status === 206) {
            const rangeInfo = parseContentRange(headers);
            if (!rangeInfo || rangeInfo.start !== receivedBytes) {
              await fetchRes?.body?.cancel().catch(() => {});
              if (fullRestartCount >= 2) {
                throw new Error(`Invalid Content-Range response while resuming ${urlString}.`);
              }
              fullRestartCount += 1;
              resetAccumulator();
              restartFullFromZero = true;
              break;
            }
            if (rangeInfo.total !== null) {
              totalBytes = rangeInfo.total;
              expectedWireTotalBytes = rangeInfo.total;
            } else {
              expectedWireTotalBytes = rangeInfo.end + 1;
            }
          } else {
            // 200 OK (full body from byte 0)
            if (receivedBytes > 0) {
              resetAccumulator();
            }
            const contentEncoding = headers.get("content-encoding")?.trim().toLowerCase() ?? "";
            const isCompressedFetchStream =
              Boolean(fetchRes) && contentEncoding.length > 0 && contentEncoding !== "identity";
            const cl = parseContentLength(headers);
            if (cl !== null && !isCompressedFetchStream) {
              expectedWireTotalBytes = cl;
              totalBytes = cl > 0 ? cl : null;
            } else {
              expectedWireTotalBytes = null;
            }
            etag = extractStrongEtag(headers);
          }

          // Consume stream or curl body bytes
          if (curlResult) {
            if (curlResult.bodyBytes.byteLength > 0) {
              chunks.push(curlResult.bodyBytes);
              receivedBytes += curlResult.bodyBytes.byteLength;
              options.onProgress?.(receivedBytes, totalBytes);
            }
            if (curlResult.error) {
              throw curlResult.error;
            }
          } else if (fetchRes) {
            if (fetchRes.body) {
              const reader = fetchRes.body.getReader();
              activeReader = reader;
              try {
                while (true) {
                  const { done, value } = await reader.read();
                  if (stalledError) {
                    throw stalledError;
                  }
                  if (done) {
                    break;
                  }
                  if (value && value.byteLength > 0) {
                    armIdleTimer();
                    chunks.push(value);
                    receivedBytes += value.byteLength;
                    options.onProgress?.(receivedBytes, totalBytes);
                  }
                }
              } finally {
                activeReader = null;
                try {
                  reader.releaseLock();
                } catch {
                  // ignore
                }
              }
            } else {
              const buf = new Uint8Array(await fetchRes.arrayBuffer());
              if (stalledError) {
                throw stalledError;
              }
              if (buf.byteLength > 0) {
                chunks.push(buf);
                receivedBytes += buf.byteLength;
                options.onProgress?.(receivedBytes, totalBytes);
              }
            }
          }

          // Detect premature EOF / silent truncation or overflow against actual HTTP wire length
          if (expectedWireTotalBytes !== null && receivedBytes < expectedWireTotalBytes) {
            throw new Error(
              `Download truncated at ${receivedBytes}/${expectedWireTotalBytes} bytes (socket closed unexpectedly)`,
            );
          }
          if (expectedWireTotalBytes !== null && receivedBytes > expectedWireTotalBytes) {
            resetAccumulator();
            throw new Error(
              `Download exceeded Content-Length (${receivedBytes}/${expectedWireTotalBytes} bytes; socket closed unexpectedly)`,
            );
          }

          return concatUint8Arrays(chunks, receivedBytes);
        } finally {
          if (idleTimer !== undefined) {
            clearTimeout(idleTimer);
          }
        }
      }

      if (restartFullFromZero) {
        // Retry immediately from byte 0 without consuming a retry slot
        attempt -= 1;
        continue;
      }

      throw new UpdateSecurityError(`Too many redirects while fetching ${options.label} from ${urlString}.`);
    } catch (err: unknown) {
      if (err instanceof UpdateSecurityError || err instanceof NonRetryableHttpDownloadError) {
        throw err;
      }
      lastError = err;

      // On transient / curl-eligible errors, retry with Range resume (and switch to curl on fallback)
      const isRetryable = isRetryableTransportError(err) || /HTTP 50[234]/.test(errorMessage(err));
      const canTryCurl = Boolean(curlBin) && !preferCurl && isCurlFallbackEligibleError(err);

      if (canTryCurl && (!isRetryable || attempt >= maxResumeRetries)) {
        preferCurl = true;
        // Give curl a fresh attempt resuming from `receivedBytes`
        attempt = Math.max(attempt - 1, -1);
        continue;
      }

      if (isRetryable && attempt < maxResumeRetries) {
        if (canTryCurl && attempt === maxResumeRetries - 1) {
          preferCurl = true;
        }
        await Bun.sleep(getRetryDelay(attempt));
        continue;
      }

      throw formatFetchFailure(
        options.label,
        new URL(urlString),
        errorMessage(lastError),
        options.networkErrorHint,
        isCurlFallbackEligibleError(lastError),
      );
    }
  }

  throw formatFetchFailure(
    options.label,
    new URL(urlString),
    errorMessage(lastError),
    options.networkErrorHint,
    isCurlFallbackEligibleError(lastError),
  );
}

/**
 * Downloads bytes with:
 * - Optional validated HTTPS mirror prefix with automatic failover to direct GitHub URL
 * - 30s idle stall watchdog (resets on every received chunk — no fixed total-time ceiling)
 * - HTTP `Range` resume (`206 Partial Content`, `416` full restart, premature EOF detection)
 * - Live chunk progress callbacks & curl streaming fallback
 */
export async function downloadBytesResilient(
  urlString: string,
  options: ResilientDownloadOptions,
): Promise<Uint8Array> {
  // Always validate the primary target URL first so insecure release URLs fail closed immediately.
  options.validateUrl(urlString, options.label);

  const maxResumeRetries = options.maxResumeRetries ?? DEFAULT_DOWNLOAD_MAX_RESUME_RETRIES;

  if (options.mirrorUrl) {
    const mirroredUrl = rewriteUrlWithMirror(urlString, options.mirrorUrl);
    if (mirroredUrl) {
      try {
        // Keep mirror retry budget tight so dead mirrors fail over quickly to direct GitHub
        const mirroredBytes = await downloadSingleUrlWithResume(
          mirroredUrl,
          options,
          Math.min(1, maxResumeRetries),
          true,
        );
        options.onResolvedSource?.("mirror");
        return mirroredBytes;
      } catch {
        options.onResetProgress?.();
      }
    }
  }

  const directBytes = await downloadSingleUrlWithResume(urlString, options, maxResumeRetries, false);
  options.onResolvedSource?.("direct");
  return directBytes;
}
