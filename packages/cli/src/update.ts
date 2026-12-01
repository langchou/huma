import { createHash, randomBytes } from "node:crypto";
import {
  accessSync,
  chmodSync,
  constants as fsConstants,
  existsSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { arch as osArch, platform as osPlatform } from "node:os";
import { basename, dirname, join } from "node:path";
import pc from "picocolors";
import {
  createHumaPaths,
  DEFAULT_DAEMON_IDLE_SECONDS,
  getDaemonStatus,
  readDaemonState,
  resolveHumaHome,
  stopDaemonProcess,
} from "@huma/core";
import cliPkg from "../package.json";
import {
  extractLocalizedReleaseNotes as i18nExtractLocalizedReleaseNotes,
  getLocale,
  type HumaLocale,
  type MessageKey,
  normalizeLocale,
  readConfigLanguage as readI18nConfigLanguage,
  resolveLocale,
  t,
} from "./i18n.ts";
import { getMenubarStatus, stopMenubarProcess } from "./menubar-macos.ts";

export type UpdateLocale = HumaLocale;

export const CURRENT_VERSION: string = cliPkg.version;
export const DEFAULT_HUMA_REPO = "langchou/huma";
export const DEFAULT_GITHUB_API_BASE = "https://api.github.com";
export const DEFAULT_UPDATE_CHECK_TTL_MS = 24 * 60 * 60 * 1000;
export const DEFAULT_NOTIFY_TIMEOUT_MS = 1_500;
export const DEFAULT_FETCH_TIMEOUT_MS = 15_000;
export const DEFAULT_DOWNLOAD_TIMEOUT_MS = 120_000;
export const SOURCE_UPDATE_COMMAND = "git pull && bun install && bun run build:binary";

export interface ParsedSemver {
  readonly major: number;
  readonly minor: number;
  readonly patch: number;
  readonly prerelease: readonly (string | number)[];
  readonly build: readonly string[];
  readonly raw: string;
  readonly normalized: string;
}

export interface ReleaseAsset {
  readonly name: string;
  readonly browserDownloadUrl: string;
  readonly size: number;
  readonly contentType: string;
}

export interface ReleaseInfo {
  readonly tagName: string;
  readonly version: string;
  readonly name: string;
  readonly body: string;
  readonly publishedAt: string | null;
  readonly htmlUrl: string;
  readonly prerelease: boolean;
  readonly assets: readonly ReleaseAsset[];
}

export type InstallMethod = "standalone-binary" | "bun" | "npm" | "source";

export interface InstallMethodInfo {
  readonly method: InstallMethod;
  readonly executablePath: string;
  readonly scriptPath?: string;
  readonly packageManagerCommand?: readonly string[];
}

export interface UpdateCheckCache {
  readonly checkedAt: string;
  readonly latestVersion: string;
  readonly tagName: string;
  readonly releaseUrl: string;
  readonly releaseNotes: string;
  readonly highlights: readonly string[];
  readonly publishedAt: string | null;
}

export type SelfUpdateStatus =
  | "updated"
  | "up-to-date"
  | "check-only"
  | "dry-run"
  | "manual-required";

export interface SelfUpdateResult {
  readonly status: SelfUpdateStatus;
  readonly updated: boolean;
  readonly updateAvailable: boolean;
  readonly currentVersion: string;
  readonly targetVersion: string;
  readonly tagName: string;
  readonly releaseName: string;
  readonly releaseUrl: string;
  readonly publishedAt: string | null;
  readonly releaseNotes: string;
  readonly localizedReleaseNotes: string;
  readonly highlights: readonly string[];
  readonly installMethod: InstallMethod;
  readonly executablePath: string;
  readonly assetName?: string;
  readonly assetSize?: number;
  readonly sha256?: string;
  readonly checksumVerified?: boolean;
  readonly command?: string;
  readonly restartedDaemon?: boolean;
  readonly restartedMenubar?: boolean;
  readonly restartError?: string;
  readonly dryRun: boolean;
  readonly forced: boolean;
  readonly checkOnly: boolean;
}

export interface MaybeNotifyUpdateResult {
  readonly notified: boolean;
  readonly refreshed: boolean;
  readonly skippedReason?:
    | "json"
    | "ci"
    | "disabled"
    | "command"
    | "non-tty"
    | "up-to-date"
    | "fetch-failed";
  readonly cache?: UpdateCheckCache | null;
  readonly banner?: string;
}

export type UpdateMessageKey =
  | "updateAvailable"
  | "alreadyUpToDate"
  | "updatedSuccess"
  | "dryRunReady"
  | "manualSourceNotice"
  | "whatsNewHeader"
  | "whatsNewShort"
  | "noReleaseNotes"
  | "installMethodLabel"
  | "binaryLabel"
  | "assetLabel"
  | "checksumLabel"
  | "checksumVerified"
  | "releaseLabel"
  | "commandLabel"
  | "runToUpgrade"
  | "runWithForce"
  | "bannerUpgradeHint"
  | "bannerSilenceHint"
  | "packageManagerUpdated";

const UPDATE_MESSAGE_KEY_MAP: Record<UpdateMessageKey, MessageKey> = {
  updateAvailable: "update.banner.available",
  alreadyUpToDate: "update.alreadyUpToDateDetail",
  updatedSuccess: "update.updatedSuccess",
  dryRunReady: "update.dryRunDetail",
  manualSourceNotice: "update.manualSourceNotice",
  whatsNewHeader: "update.whatsNewHeader",
  whatsNewShort: "update.banner.whatsNew",
  noReleaseNotes: "update.noReleaseNotes",
  installMethodLabel: "update.installMethodLabel",
  binaryLabel: "update.binaryLabel",
  assetLabel: "update.assetLabel",
  checksumLabel: "update.checksumLabel",
  checksumVerified: "update.checksumVerifiedShort",
  releaseLabel: "update.releaseLabel",
  commandLabel: "update.commandLabel",
  runToUpgrade: "update.runToUpgrade",
  runWithForce: "update.runWithForce",
  bannerUpgradeHint: "update.banner.action",
  bannerSilenceHint: "update.banner.silence",
  packageManagerUpdated: "update.packageManagerUpdated",
};

export interface UpdateI18nAdapter {
  readonly getLocale?: () => UpdateLocale;
  readonly translate?: (
    key: UpdateMessageKey,
    params?: Record<string, string | number>,
    locale?: UpdateLocale,
  ) => string | undefined;
}

let customI18nAdapter: UpdateI18nAdapter | null = null;

/**
 * Allows tests or callers to override locale resolution or translation
 * on top of the default `./i18n.ts` integration.
 */
export function configureUpdateI18n(adapter: UpdateI18nAdapter | null): void {
  customI18nAdapter = adapter;
}

export function normalizeUpdateLocale(raw?: string | null): UpdateLocale | null {
  return normalizeLocale(raw);
}

export function resolveUpdateLocale(options?: {
  locale?: string | null;
  humaHome?: string;
  env?: Record<string, string | undefined>;
}): UpdateLocale {
  const explicit = normalizeLocale(options?.locale);
  if (explicit) {
    return explicit;
  }

  const env = options?.env ?? process.env;
  const fromHumaLang = normalizeLocale(env.HUMA_LANG);
  if (fromHumaLang) {
    return fromHumaLang;
  }

  if (customI18nAdapter?.getLocale) {
    return customI18nAdapter.getLocale();
  }

  const configLang = readI18nConfigLanguage(options?.humaHome ?? env.HUMA_HOME);
  return resolveLocale({ configLang, env });
}

function translateUpdate(
  key: UpdateMessageKey,
  locale: UpdateLocale,
  params?: Record<string, string | number>,
): string {
  const custom = customI18nAdapter?.translate?.(key, params, locale);
  if (typeof custom === "string") {
    return custom;
  }
  return t(UPDATE_MESSAGE_KEY_MAP[key], params, locale);
}

export function getCurrentVersion(env: Record<string, string | undefined> = process.env): string {
  const override = env.HUMA_CURRENT_VERSION?.trim();
  return override && override.length > 0 ? normalizeVersion(override) : CURRENT_VERSION;
}

// ---------------------------------------------------------------------------
// Strict SemVer 2.0.0 parsing & comparison
// ---------------------------------------------------------------------------

const SEMVER_REGEX =
  /^[vV]?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;

export function parseSemver(raw: string): ParsedSemver {
  const trimmed = raw.trim();
  const match = SEMVER_REGEX.exec(trimmed);
  if (!match) {
    throw new Error(`Invalid semver version: "${raw}"`);
  }

  const major = Number.parseInt(match[1]!, 10);
  const minor = Number.parseInt(match[2]!, 10);
  const patch = Number.parseInt(match[3]!, 10);
  const prereleaseRaw = match[4];
  const buildRaw = match[5];

  const prerelease: (string | number)[] = prereleaseRaw
    ? prereleaseRaw.split(".").map((ident) => (/^\d+$/.test(ident) ? Number.parseInt(ident, 10) : ident))
    : [];
  const build: string[] = buildRaw ? buildRaw.split(".") : [];

  const normalized =
    `${major}.${minor}.${patch}` +
    (prereleaseRaw ? `-${prereleaseRaw}` : "") +
    (buildRaw ? `+${buildRaw}` : "");

  return {
    major,
    minor,
    patch,
    prerelease,
    build,
    raw,
    normalized,
  };
}

export function isValidSemver(raw: string): boolean {
  return SEMVER_REGEX.test(raw.trim());
}

export function normalizeVersion(raw: string): string {
  const trimmed = raw.trim();
  if (isValidSemver(trimmed)) {
    return parseSemver(trimmed).normalized;
  }
  return trimmed.replace(/^[vV]/, "");
}

export function toReleaseTag(versionOrTag: string): string {
  const trimmed = versionOrTag.trim();
  if (trimmed.startsWith("v") || trimmed.startsWith("V")) {
    return `v${trimmed.slice(1)}`;
  }
  return `v${trimmed}`;
}

/**
 * Strict SemVer 2.0.0 precedence comparison.
 * Returns -1 if a < b, 0 if a == b, 1 if a > b.
 * Build metadata (+...) is ignored per SemVer 2.0.0 section 10.
 */
export function compareSemver(a: string, b: string): -1 | 0 | 1 {
  const va = parseSemver(a);
  const vb = parseSemver(b);

  if (va.major !== vb.major) return va.major < vb.major ? -1 : 1;
  if (va.minor !== vb.minor) return va.minor < vb.minor ? -1 : 1;
  if (va.patch !== vb.patch) return va.patch < vb.patch ? -1 : 1;

  const aHasPre = va.prerelease.length > 0;
  const bHasPre = vb.prerelease.length > 0;

  if (!aHasPre && !bHasPre) return 0;
  if (aHasPre && !bHasPre) return -1;
  if (!aHasPre && bHasPre) return 1;

  const maxLen = Math.max(va.prerelease.length, vb.prerelease.length);
  for (let i = 0; i < maxLen; i += 1) {
    const idA = va.prerelease[i];
    const idB = vb.prerelease[i];
    if (idA === undefined) return -1;
    if (idB === undefined) return 1;
    if (idA === idB) continue;

    const aIsNum = typeof idA === "number";
    const bIsNum = typeof idB === "number";
    if (aIsNum && bIsNum) {
      return idA < idB ? -1 : 1;
    }
    if (aIsNum && !bIsNum) return -1;
    if (!aIsNum && bIsNum) return 1;
    return String(idA) < String(idB) ? -1 : 1;
  }

  return 0;
}

// ---------------------------------------------------------------------------
// Release notes extraction & terminal formatting
// ---------------------------------------------------------------------------

export function extractLocalizedReleaseNotes(body: string, locale: UpdateLocale = getLocale()): string {
  return i18nExtractLocalizedReleaseNotes(body, locale);
}

function stripInlineMarkdown(text: string): string {
  return text
    .replace(/\[([^\]]+)\]\(([^)]+)\)/g, "$1")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/__([^_]+)__/g, "$1")
    .replace(/(^|[\s(])\*([^*]+)\*(?=[\s).,;:!?]|$)/g, "$1$2")
    .replace(/(^|[\s(])_([^_]+)_(?=[\s).,;:!?]|$)/g, "$1$2")
    .replace(/\s+/g, " ")
    .trim();
}

function styleInlineMarkdown(text: string): string {
  return text
    .replace(/\[([^\]]+)\]\(([^)]+)\)/g, (_m, label: string, url: string) =>
      label.trim() === url.trim() ? pc.cyan(label) : `${label} ${pc.dim(`(${url})`)}`,
    )
    .replace(/`([^`]+)`/g, (_m, code: string) => pc.cyan(code))
    .replace(/\*\*([^*]+)\*\*/g, (_m, bold: string) => pc.bold(bold))
    .replace(/__([^_]+)__/g, (_m, bold: string) => pc.bold(bold));
}

export function extractReleaseHighlights(
  body: string,
  maxBullets: number = 3,
  locale: UpdateLocale = getLocale(),
): string[] {
  if (maxBullets <= 0) {
    return [];
  }
  const localized = extractLocalizedReleaseNotes(body, locale);
  if (!localized) {
    return [];
  }

  const bullets: string[] = [];
  const fallbackParagraphs: string[] = [];
  let inCodeBlock = false;

  for (const rawLine of localized.split(/\r?\n/)) {
    if (/^\s*```/.test(rawLine)) {
      inCodeBlock = !inCodeBlock;
      continue;
    }
    if (inCodeBlock) {
      continue;
    }

    const bulletMatch = /^\s*(?:[-*+]|\d+\.)\s+(.+)$/.exec(rawLine);
    if (bulletMatch) {
      const cleaned = stripInlineMarkdown(bulletMatch[1]!);
      if (cleaned) {
        bullets.push(cleaned.length > 110 ? `${cleaned.slice(0, 107).trimEnd()}...` : cleaned);
        if (bullets.length >= maxBullets) {
          return bullets;
        }
      }
      continue;
    }

    const line = rawLine.trim();
    if (line && !/^#{1,6}\s/.test(line) && !/^[-*_]{3,}$/.test(line)) {
      const cleaned = stripInlineMarkdown(line);
      if (cleaned) {
        fallbackParagraphs.push(cleaned.length > 110 ? `${cleaned.slice(0, 107).trimEnd()}...` : cleaned);
      }
    }
  }

  if (bullets.length > 0) {
    return bullets.slice(0, maxBullets);
  }
  return fallbackParagraphs.slice(0, maxBullets);
}

export function formatReleaseNotesForTerminal(
  body: string,
  options?: { locale?: UpdateLocale; indent?: string; maxLines?: number },
): string {
  const locale = options?.locale ?? getLocale();
  const indent = options?.indent ?? "  ";
  const localized = extractLocalizedReleaseNotes(body, locale);
  if (!localized) {
    return `${indent}${pc.dim(translateUpdate("noReleaseNotes", locale))}`;
  }

  const out: string[] = [];
  let inCodeBlock = false;
  let lastWasBlank = true;

  for (const rawLine of localized.split(/\r?\n/)) {
    if (/^\s*```/.test(rawLine)) {
      inCodeBlock = !inCodeBlock;
      continue;
    }

    if (inCodeBlock) {
      out.push(`${indent}  ${pc.dim(rawLine)}`);
      lastWasBlank = false;
      continue;
    }

    const trimmed = rawLine.trim();
    if (!trimmed) {
      if (!lastWasBlank) {
        out.push("");
        lastWasBlank = true;
      }
      continue;
    }

    if (/^[-*_]{3,}$/.test(trimmed)) {
      out.push(`${indent}${pc.dim("────────────────────────────────────────")}`);
      lastWasBlank = false;
      continue;
    }

    const headingMatch = /^(#{1,6})\s+(.+)$/.exec(trimmed);
    if (headingMatch) {
      const level = headingMatch[1]!.length;
      const text = stripInlineMarkdown(headingMatch[2]!);
      if (!lastWasBlank && out.length > 0) {
        out.push("");
      }
      out.push(
        level <= 2
          ? `${indent}${pc.bold(pc.cyan(text))}`
          : `${indent}${pc.bold(text)}`,
      );
      lastWasBlank = false;
      continue;
    }

    const bulletMatch = /^(\s*)[-*+]\s+(.+)$/.exec(rawLine);
    if (bulletMatch) {
      const extraIndent = " ".repeat(Math.min(bulletMatch[1]!.length, 6));
      out.push(`${indent}${extraIndent}${pc.dim("-")} ${styleInlineMarkdown(bulletMatch[2]!.trim())}`);
      lastWasBlank = false;
      continue;
    }

    const orderedMatch = /^(\s*)(\d+)\.\s+(.+)$/.exec(rawLine);
    if (orderedMatch) {
      const extraIndent = " ".repeat(Math.min(orderedMatch[1]!.length, 6));
      out.push(`${indent}${extraIndent}${pc.dim(`${orderedMatch[2]}.`)} ${styleInlineMarkdown(orderedMatch[3]!.trim())}`);
      lastWasBlank = false;
      continue;
    }

    out.push(`${indent}${styleInlineMarkdown(trimmed)}`);
    lastWasBlank = false;
  }

  while (out.length > 0 && out[out.length - 1] === "") {
    out.pop();
  }

  if (options?.maxLines && out.length > options.maxLines) {
    return [...out.slice(0, options.maxLines), `${indent}${pc.dim("...")}`].join("\n");
  }

  return out.join("\n");
}

// ---------------------------------------------------------------------------
// Release fetching from GitHub API (or hermetic mock server)
// ---------------------------------------------------------------------------

export interface FetchReleaseOptions {
  readonly repo?: string;
  readonly apiBase?: string;
  readonly downloadBase?: string;
  readonly version?: string;
  readonly timeoutMs?: number;
  readonly token?: string;
  readonly currentVersion?: string;
  readonly env?: Record<string, string | undefined>;
  readonly fetchImpl?: typeof fetch;
}

interface GitHubReleaseAssetPayload {
  name?: unknown;
  browser_download_url?: unknown;
  size?: unknown;
  content_type?: unknown;
}

interface GitHubReleasePayload {
  tag_name?: unknown;
  name?: unknown;
  body?: unknown;
  published_at?: unknown;
  html_url?: unknown;
  prerelease?: unknown;
  assets?: unknown;
  message?: unknown;
}

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "::1", "[::1]"]);
const REPO_SLUG_REGEX = /^[A-Za-z0-9._-]+\/[A-Za-z0-9._-]+$/;
const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);
const MAX_REDIRECTS = 5;

export function validateRepoSlug(raw: string): string {
  const trimmed = raw.trim();
  if (!REPO_SLUG_REGEX.test(trimmed)) {
    throw new Error(`Invalid GitHub repository "${raw}": expected "<owner>/<repo>" format.`);
  }
  const [owner, name] = trimmed.split("/");
  if (!owner || !name || owner === "." || owner === ".." || name === "." || name === "..") {
    throw new Error(`Invalid GitHub repository "${raw}": path traversal segments are not allowed.`);
  }
  return trimmed;
}

export function validateReleaseUrl(urlString: string, label: string): URL {
  let parsed: URL;
  try {
    parsed = new URL(urlString);
  } catch {
    throw new Error(`Invalid ${label} URL: "${urlString}".`);
  }
  const hostname = parsed.hostname.toLowerCase();
  if (parsed.protocol === "https:") {
    return parsed;
  }
  if (parsed.protocol === "http:" && LOOPBACK_HOSTS.has(hostname)) {
    return parsed;
  }
  throw new Error(
    `Refusing insecure ${label} URL "${urlString}": only https: (or http: on loopback for testing) is allowed.`,
  );
}

function validateRedirectResponseUrl(requestUrl: URL, responseUrl: string | undefined, label: string): void {
  if (!responseUrl || responseUrl.trim().length === 0) {
    return;
  }
  const finalUrl = validateReleaseUrl(responseUrl, `redirected ${label}`);
  if (requestUrl.protocol === "https:" && finalUrl.protocol !== "https:") {
    throw new Error(
      `Refusing protocol downgrade on ${label} redirect from ${requestUrl.href} to ${finalUrl.href}.`,
    );
  }
}

async function fetchWithSafeRedirects(
  urlString: string,
  options: {
    label: string;
    headers: Record<string, string>;
    timeoutMs: number;
    fetchImpl: typeof fetch;
  },
): Promise<Response> {
  let currentUrl = validateReleaseUrl(urlString, options.label);
  const hopHeaders: Record<string, string> = { ...options.headers };

  for (let redirects = 0; redirects <= MAX_REDIRECTS; redirects += 1) {
    let response: Response;
    try {
      response = await options.fetchImpl(currentUrl.href, {
        headers: hopHeaders,
        redirect: "manual",
        signal: AbortSignal.timeout(options.timeoutMs),
      });
    } catch (error: unknown) {
      const detail = error instanceof Error ? error.message : String(error);
      throw new Error(`Failed to fetch ${options.label} from ${currentUrl.href}: ${detail}`);
    }

    if (REDIRECT_STATUSES.has(response.status)) {
      const location = response.headers.get("location");
      if (!location) {
        return response;
      }
      if (redirects >= MAX_REDIRECTS) {
        throw new Error(`Too many redirects while fetching ${options.label} from ${urlString}.`);
      }
      let nextUrl: URL;
      try {
        nextUrl = new URL(location, currentUrl);
      } catch {
        throw new Error(`Invalid redirect location "${location}" while fetching ${options.label}.`);
      }
      validateReleaseUrl(nextUrl.href, `redirected ${options.label}`);
      if (currentUrl.protocol === "https:" && nextUrl.protocol !== "https:") {
        throw new Error(
          `Refusing protocol downgrade on ${options.label} redirect from ${currentUrl.href} to ${nextUrl.href}.`,
        );
      }
      if (nextUrl.origin !== currentUrl.origin) {
        delete hopHeaders.Authorization;
      }
      currentUrl = nextUrl;
      continue;
    }

    validateRedirectResponseUrl(currentUrl, response.url, options.label);
    return response;
  }

  throw new Error(`Too many redirects while fetching ${options.label} from ${urlString}.`);
}

function isGitHubApiHost(urlString: string): boolean {
  try {
    const parsed = new URL(urlString);
    return parsed.protocol === "https:" && parsed.hostname.toLowerCase() === "api.github.com";
  } catch {
    return false;
  }
}

export async function fetchReleaseInfo(options?: FetchReleaseOptions): Promise<ReleaseInfo> {
  const env = options?.env ?? process.env;
  const repo = validateRepoSlug(options?.repo ?? env.HUMA_REPO ?? DEFAULT_HUMA_REPO);
  const apiBase = (options?.apiBase ?? env.HUMA_RELEASES_API_URL ?? DEFAULT_GITHUB_API_BASE)
    .trim()
    .replace(/\/+$/, "");
  validateReleaseUrl(apiBase, "releases API base");

  const downloadBaseRaw = options?.downloadBase ?? env.HUMA_RELEASES_DOWNLOAD_BASE;
  const downloadBase = downloadBaseRaw?.trim() ? downloadBaseRaw.trim().replace(/\/+$/, "") : undefined;
  if (downloadBase) {
    validateReleaseUrl(downloadBase, "releases download base");
  }

  const timeoutMs = options?.timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS;
  const fetchImpl = options?.fetchImpl ?? globalThis.fetch;
  const currentVersion = options?.currentVersion ?? getCurrentVersion(env);

  let requestedTag: string | undefined;
  if (options?.version !== undefined) {
    const trimmedVersion = options.version.trim();
    if (!isValidSemver(trimmedVersion)) {
      throw new Error(
        `Invalid release version "${options.version}": expected a valid semver tag such as v0.2.3.`,
      );
    }
    requestedTag = toReleaseTag(trimmedVersion);
  }

  const endpoint = requestedTag
    ? `${apiBase}/repos/${repo}/releases/tags/${encodeURIComponent(requestedTag)}`
    : `${apiBase}/repos/${repo}/releases/latest`;
  validateReleaseUrl(endpoint, "release endpoint");

  const headers: Record<string, string> = {
    Accept: "application/vnd.github+json",
    "User-Agent": `huma-cli/${currentVersion}`,
  };

  const token =
    options?.token ??
    (isGitHubApiHost(apiBase) ? (env.HUMA_GITHUB_TOKEN ?? env.GITHUB_TOKEN ?? env.GH_TOKEN) : undefined);
  if (token && token.trim().length > 0) {
    headers.Authorization = `Bearer ${token.trim()}`;
  }

  const response = await fetchWithSafeRedirects(endpoint, {
    label: "release metadata",
    headers,
    timeoutMs,
    fetchImpl,
  });

  if (!response.ok) {
    let apiMessage = "";
    try {
      const errBody = (await response.json()) as { message?: unknown };
      if (typeof errBody.message === "string" && errBody.message.trim()) {
        apiMessage = ` (${errBody.message.trim()})`;
      }
    } catch {
      // ignore non-JSON error body
    }

    if (response.status === 404) {
      if (requestedTag) {
        throw new Error(`Release "${requestedTag}" was not found in ${repo}${apiMessage}.`);
      }
      throw new Error(`No published releases found for ${repo}${apiMessage}.`);
    }
    if (response.status === 403 || response.status === 429) {
      throw new Error(
        `GitHub API rate limit or access error (HTTP ${response.status})${apiMessage}. Try again later or set GITHUB_TOKEN.`,
      );
    }
    throw new Error(`GitHub Releases API returned HTTP ${response.status}${apiMessage} for ${endpoint}.`);
  }

  const payload = (await response.json()) as GitHubReleasePayload;
  if (typeof payload.tag_name !== "string" || payload.tag_name.trim().length === 0) {
    throw new Error(`Invalid release metadata returned by ${endpoint}: missing tag_name.`);
  }

  const tagName = payload.tag_name.trim();
  const version = normalizeVersion(tagName);
  const name = typeof payload.name === "string" && payload.name.trim().length > 0 ? payload.name.trim() : tagName;
  const body = typeof payload.body === "string" ? payload.body : "";
  const publishedAt = typeof payload.published_at === "string" && payload.published_at.trim()
    ? payload.published_at.trim()
    : null;
  const fallbackHtmlUrl = `https://github.com/${repo}/releases/tag/${encodeURIComponent(tagName)}`;
  let htmlUrl = fallbackHtmlUrl;
  if (typeof payload.html_url === "string" && payload.html_url.trim().length > 0) {
    const candidateHtmlUrl = payload.html_url.trim();
    try {
      validateReleaseUrl(candidateHtmlUrl, "release page");
      htmlUrl = candidateHtmlUrl;
    } catch {
      htmlUrl = fallbackHtmlUrl;
    }
  }

  const rawAssets = Array.isArray(payload.assets) ? (payload.assets as GitHubReleaseAssetPayload[]) : [];
  const assets: ReleaseAsset[] = [];
  for (const item of rawAssets) {
    if (typeof item.name !== "string" || !item.name.trim()) {
      continue;
    }
    const assetName = item.name.trim();
    const originalUrl = typeof item.browser_download_url === "string" ? item.browser_download_url.trim() : "";
    const browserDownloadUrl = downloadBase ? `${downloadBase}/${encodeURIComponent(assetName)}` : originalUrl;
    if (!browserDownloadUrl) {
      continue;
    }
    assets.push({
      name: assetName,
      browserDownloadUrl,
      size: typeof item.size === "number" && Number.isFinite(item.size) ? item.size : 0,
      contentType: typeof item.content_type === "string" ? item.content_type : "application/octet-stream",
    });
  }

  return {
    tagName,
    version,
    name,
    body,
    publishedAt,
    htmlUrl,
    prerelease: Boolean(payload.prerelease),
    assets,
  };
}

// ---------------------------------------------------------------------------
// Installation method & target platform detection
// ---------------------------------------------------------------------------

export interface DetectInstallMethodOptions {
  readonly execPath?: string;
  readonly argv1?: string;
  readonly env?: Record<string, string | undefined>;
  readonly overrideMethod?: InstallMethod;
  readonly overrideBinaryPath?: string;
}

const RUNTIME_BINARIES = new Set(["bun", "bun.exe", "node", "node.exe"]);

export function detectInstallMethod(options?: DetectInstallMethodOptions): InstallMethodInfo {
  const env = options?.env ?? process.env;
  const execPath = options?.overrideBinaryPath ?? env.HUMA_BINARY_PATH ?? options?.execPath ?? process.execPath;
  const argv1 = options?.argv1 !== undefined ? options.argv1 : process.argv[1];

  const envMethodRaw = env.HUMA_INSTALL_METHOD?.trim();
  const validEnvMethod: InstallMethod | undefined =
    envMethodRaw === "standalone-binary" ||
    envMethodRaw === "bun" ||
    envMethodRaw === "npm" ||
    envMethodRaw === "source"
      ? envMethodRaw
      : undefined;

  const forcedMethod = options?.overrideMethod ?? validEnvMethod;
  if (forcedMethod) {
    return {
      method: forcedMethod,
      executablePath: execPath,
      scriptPath: argv1,
    };
  }

  const normalizedArgv1 = argv1 ? argv1.replace(/\\/g, "/") : "";
  const isBunVirtualEntry =
    normalizedArgv1.startsWith("/$bunfs/") ||
    normalizedArgv1.startsWith("B:/~BUN/") ||
    normalizedArgv1.startsWith("b:/~bun/");

  const execBase = basename(execPath).toLowerCase();
  const isScriptExtension = /\.(?:ts|tsx|js|mjs|cjs)$/i.test(normalizedArgv1);

  if (isBunVirtualEntry || (!RUNTIME_BINARIES.has(execBase) && (!normalizedArgv1 || !isScriptExtension))) {
    return {
      method: "standalone-binary",
      executablePath: execPath,
      scriptPath: argv1,
    };
  }

  let resolvedArgv1 = normalizedArgv1;
  if (argv1 && !isBunVirtualEntry && existsSync(argv1)) {
    try {
      resolvedArgv1 = realpathSync(argv1).replace(/\\/g, "/");
    } catch {
      // keep raw normalizedArgv1
    }
  }

  const bunInstallRoot = env.BUN_INSTALL?.trim().replace(/\\/g, "/");
  const candidatePaths = [normalizedArgv1, resolvedArgv1];
  const isHumaNpmPackage = candidatePaths.some(
    (p) =>
      p.includes("/node_modules/huma-git/") ||
      p.endsWith("/huma-git/bin/huma.mjs") ||
      p.endsWith("/huma-git/dist/index.js"),
  );

  if (isHumaNpmPackage) {
    const isBunManaged = candidatePaths.some(
      (p) =>
        p.includes("/.bun/") ||
        (Boolean(bunInstallRoot) && p.startsWith(bunInstallRoot!)),
    );
    return {
      method: isBunManaged ? "bun" : "npm",
      executablePath: execPath,
      scriptPath: argv1,
    };
  }

  return {
    method: "source",
    executablePath: execPath,
    scriptPath: argv1,
  };
}

export function detectTargetAsset(
  platform: NodeJS.Platform = osPlatform(),
  arch: string = osArch(),
): { target: string; assetName: string } {
  let osPart: string;
  if (platform === "darwin") {
    osPart = "darwin";
  } else if (platform === "linux") {
    osPart = "linux";
  } else {
    throw new Error(
      `Unsupported operating system "${platform}" for standalone binary self-update (supported: darwin, linux).`,
    );
  }

  let archPart: string;
  if (arch === "arm64" || arch === "aarch64") {
    archPart = "arm64";
  } else if (arch === "x64" || arch === "x86_64" || arch === "amd64") {
    archPart = "x64";
  } else {
    throw new Error(
      `Unsupported CPU architecture "${arch}" for standalone binary self-update (supported: arm64, x64).`,
    );
  }

  const target = `${osPart}-${archPart}`;
  return { target, assetName: `huma-${target}` };
}

// ---------------------------------------------------------------------------
// SHA-256 checksum parsing & verification
// ---------------------------------------------------------------------------

export function computeSha256(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}

export function parseChecksumsFile(content: string): Map<string, string> {
  const checksums = new Map<string, string>();
  for (const rawLine of content.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) {
      continue;
    }
    const match = /^([0-9a-fA-F]{64})\s+\*?(.+)$/.exec(line);
    if (!match) {
      continue;
    }
    const digest = match[1]!.toLowerCase();
    const rawName = match[2]!.trim().replace(/^\.\//, "");
    if (rawName) {
      checksums.set(rawName, digest);
      const base = basename(rawName);
      if (base && !checksums.has(base)) {
        checksums.set(base, digest);
      }
    }
  }
  return checksums;
}

async function downloadBytes(
  url: string,
  options: { fetchImpl: typeof fetch; timeoutMs: number; currentVersion: string },
): Promise<Uint8Array> {
  validateReleaseUrl(url, "asset download");

  const response = await fetchWithSafeRedirects(url, {
    label: "asset download",
    headers: {
      "User-Agent": `huma-cli/${options.currentVersion}`,
    },
    timeoutMs: options.timeoutMs,
    fetchImpl: options.fetchImpl,
  });

  if (!response.ok) {
    throw new Error(`Failed to download ${url}: HTTP ${response.status}.`);
  }

  const bytes = new Uint8Array(await response.arrayBuffer());
  if (bytes.byteLength === 0) {
    throw new Error(`Downloaded asset from ${url} is empty (0 bytes).`);
  }
  return bytes;
}

function resolveWritableBinaryTarget(rawPath: string): string {
  const targetPath = existsSync(rawPath)
    ? (() => {
        try {
          return realpathSync(rawPath);
        } catch {
          return rawPath;
        }
      })()
    : rawPath;

  const parentDir = dirname(targetPath);
  if (!existsSync(parentDir)) {
    throw new Error(`Target binary directory does not exist: ${parentDir}`);
  }

  if (existsSync(targetPath)) {
    const stats = statSync(targetPath);
    if (!stats.isFile()) {
      throw new Error(`Target executable path is not a regular file: ${targetPath}`);
    }
  }

  try {
    accessSync(parentDir, fsConstants.W_OK);
    if (existsSync(targetPath)) {
      accessSync(targetPath, fsConstants.W_OK);
    }
  } catch {
    throw new Error(
      `Target executable is not writable: ${targetPath}. Check file permissions or re-run with elevated privileges.`,
    );
  }

  return targetPath;
}

function writeBinaryAtomically(targetPath: string, bytes: Uint8Array): void {
  const suffix = randomBytes(6).toString("hex");
  const tmpPath = `${targetPath}.tmp.${process.pid}.${suffix}`;
  let created = false;
  try {
    writeFileSync(tmpPath, bytes, { mode: 0o755, flag: "wx" });
    created = true;
    chmodSync(tmpPath, 0o755);
    renameSync(tmpPath, targetPath);
  } catch (error: unknown) {
    const code = (error as NodeJS.ErrnoException | null)?.code;
    if (created || (code && code !== "EEXIST")) {
      try {
        rmSync(tmpPath, { force: true });
      } catch {
        // ignore cleanup error
      }
    }
    const detail = error instanceof Error ? error.message : String(error);
    throw new Error(`Failed to replace binary at ${targetPath}: ${detail}`);
  }
}

// ---------------------------------------------------------------------------
// Update check cache (~/.huma/update-check.json) & non-intrusive reminder
// ---------------------------------------------------------------------------

export function getUpdateCheckCachePath(humaHome?: string): string {
  return join(resolveHumaHome(humaHome), "update-check.json");
}

export function readUpdateCheckCache(humaHome?: string): UpdateCheckCache | null {
  try {
    const cachePath = getUpdateCheckCachePath(humaHome);
    if (!existsSync(cachePath)) {
      return null;
    }
    const parsed = JSON.parse(readFileSync(cachePath, "utf-8")) as Partial<UpdateCheckCache>;
    if (
      typeof parsed.checkedAt !== "string" ||
      typeof parsed.latestVersion !== "string" ||
      typeof parsed.tagName !== "string" ||
      !isValidSemver(parsed.latestVersion)
    ) {
      return null;
    }
    return {
      checkedAt: parsed.checkedAt,
      latestVersion: normalizeVersion(parsed.latestVersion),
      tagName: parsed.tagName,
      releaseUrl: typeof parsed.releaseUrl === "string" ? parsed.releaseUrl : "",
      releaseNotes: typeof parsed.releaseNotes === "string" ? parsed.releaseNotes : "",
      highlights: Array.isArray(parsed.highlights)
        ? parsed.highlights.filter((item): item is string => typeof item === "string")
        : [],
      publishedAt: typeof parsed.publishedAt === "string" ? parsed.publishedAt : null,
    };
  } catch {
    return null;
  }
}

export function writeUpdateCheckCache(cache: UpdateCheckCache, humaHome?: string): void {
  const cachePath = getUpdateCheckCachePath(humaHome);
  mkdirSync(dirname(cachePath), { recursive: true });
  const suffix = randomBytes(6).toString("hex");
  const tmpPath = `${cachePath}.tmp.${process.pid}.${suffix}`;
  let created = false;
  try {
    writeFileSync(tmpPath, `${JSON.stringify(cache, null, 2)}\n`, {
      encoding: "utf-8",
      mode: 0o600,
      flag: "wx",
    });
    created = true;
    renameSync(tmpPath, cachePath);
  } catch (error: unknown) {
    const code = (error as NodeJS.ErrnoException | null)?.code;
    if (created || (code && code !== "EEXIST")) {
      try {
        rmSync(tmpPath, { force: true });
      } catch {
        // ignore cleanup failure
      }
    }
  }
}

export function buildUpdateCacheFromRelease(
  release: ReleaseInfo,
  now: Date = new Date(),
  locale: UpdateLocale = "en",
): UpdateCheckCache {
  return {
    checkedAt: now.toISOString(),
    latestVersion: release.version,
    tagName: release.tagName,
    releaseUrl: release.htmlUrl,
    releaseNotes: release.body,
    highlights: extractReleaseHighlights(release.body, 3, locale),
    publishedAt: release.publishedAt,
  };
}

export function formatUpdateBanner(options: {
  readonly currentVersion: string;
  readonly cache: UpdateCheckCache;
  readonly locale?: UpdateLocale;
}): string {
  const locale = options.locale ?? getLocale();
  const current = normalizeVersion(options.currentVersion);
  const latest = normalizeVersion(options.cache.latestVersion);
  const dynamicHighlights = options.cache.releaseNotes
    ? extractReleaseHighlights(options.cache.releaseNotes, 3, locale)
    : [];
  const highlights = dynamicHighlights.length > 0 ? dynamicHighlights : options.cache.highlights.slice(0, 3);

  const rule = pc.dim("────────────────────────────────────────────────────────────");
  const lines: string[] = [
    "",
    rule,
    pc.yellow(pc.bold(translateUpdate("updateAvailable", locale, { current, latest }))),
  ];

  if (highlights.length > 0) {
    lines.push(pc.bold(translateUpdate("whatsNewShort", locale)));
    for (const item of highlights) {
      lines.push(`  ${pc.dim("-")} ${item}`);
    }
  }

  const upgradeHint = pc.cyan(translateUpdate("bannerUpgradeHint", locale));
  const silenceHint = pc.dim(`(${translateUpdate("bannerSilenceHint", locale)})`);
  lines.push(`${upgradeHint} ${silenceHint}`);
  lines.push(rule);
  lines.push("");

  return lines.join("\n");
}

export interface MaybeNotifyUpdateOptions {
  readonly humaHome?: string;
  readonly commandName?: string;
  readonly json?: boolean;
  readonly currentVersion?: string;
  readonly locale?: string | null;
  readonly ttlMs?: number;
  readonly timeoutMs?: number;
  readonly now?: number;
  readonly isTTY?: boolean;
  readonly repo?: string;
  readonly apiBase?: string;
  readonly env?: Record<string, string | undefined>;
  readonly fetchImpl?: typeof fetch;
  readonly writeStderr?: (text: string) => void;
}

const SKIPPED_NOTIFY_COMMANDS = new Set(["update", "upgrade", "daemon _run", "_run"]);

function isTruthyEnvFlag(value: string | undefined): boolean {
  if (!value) {
    return false;
  }
  const normalized = value.trim().toLowerCase();
  return normalized === "1" || normalized === "true" || normalized === "yes";
}

export async function maybeNotifyUpdate(
  options?: MaybeNotifyUpdateOptions,
): Promise<MaybeNotifyUpdateResult> {
  const env = options?.env ?? process.env;

  if (options?.json) {
    return { notified: false, refreshed: false, skippedReason: "json" };
  }
  if (isTruthyEnvFlag(env.CI)) {
    return { notified: false, refreshed: false, skippedReason: "ci" };
  }
  if (isTruthyEnvFlag(env.HUMA_NO_UPDATE_CHECK)) {
    return { notified: false, refreshed: false, skippedReason: "disabled" };
  }

  const cmd = options?.commandName?.trim().toLowerCase();
  if (cmd && SKIPPED_NOTIFY_COMMANDS.has(cmd)) {
    return { notified: false, refreshed: false, skippedReason: "command" };
  }

  const forceCheck = isTruthyEnvFlag(env.HUMA_FORCE_UPDATE_CHECK);
  const isTTY = options?.isTTY ?? (forceCheck ? true : Boolean(process.stderr.isTTY));
  if (!isTTY) {
    return { notified: false, refreshed: false, skippedReason: "non-tty" };
  }

  const humaHome = options?.humaHome ?? env.HUMA_HOME;
  const currentVersion = options?.currentVersion ?? getCurrentVersion(env);
  const locale = resolveUpdateLocale({ locale: options?.locale, humaHome, env });
  const envTtl = env.HUMA_UPDATE_CHECK_TTL_MS ? Number.parseInt(env.HUMA_UPDATE_CHECK_TTL_MS, 10) : NaN;
  const ttlMs =
    options?.ttlMs ?? (Number.isFinite(envTtl) && envTtl >= 0 ? envTtl : DEFAULT_UPDATE_CHECK_TTL_MS);
  const nowMs = options?.now ?? Date.now();
  const writeStderr = options?.writeStderr ?? ((text: string) => { process.stderr.write(text); });

  let cache = readUpdateCheckCache(humaHome);
  const checkedAtMs = cache ? Date.parse(cache.checkedAt) : NaN;
  const isFresh = Boolean(cache && Number.isFinite(checkedAtMs) && nowMs - checkedAtMs < ttlMs);

  let refreshed = false;
  if (!isFresh) {
    try {
      const release = await fetchReleaseInfo({
        repo: options?.repo,
        apiBase: options?.apiBase,
        timeoutMs: options?.timeoutMs ?? DEFAULT_NOTIFY_TIMEOUT_MS,
        currentVersion,
        env,
        fetchImpl: options?.fetchImpl,
      });
      cache = buildUpdateCacheFromRelease(release, new Date(nowMs), locale);
      refreshed = true;
      try {
        writeUpdateCheckCache(cache, humaHome);
      } catch {
        // Never fail CLI commands if cache cannot be written
      }
    } catch {
      return { notified: false, refreshed: false, skippedReason: "fetch-failed", cache };
    }
  }

  if (!cache) {
    return { notified: false, refreshed, skippedReason: "fetch-failed" };
  }

  let hasNewer = false;
  try {
    hasNewer = compareSemver(cache.latestVersion, currentVersion) > 0;
  } catch {
    return { notified: false, refreshed, skippedReason: "up-to-date", cache };
  }

  if (!hasNewer) {
    return { notified: false, refreshed, skippedReason: "up-to-date", cache };
  }

  const banner = formatUpdateBanner({ currentVersion, cache, locale });
  writeStderr(banner);

  return {
    notified: true,
    refreshed,
    cache,
    banner,
  };
}

// ---------------------------------------------------------------------------
// Self-update orchestration (`huma update`)
// ---------------------------------------------------------------------------

export interface SpawnResultLike {
  readonly exitCode: number;
  readonly stdout?: string;
  readonly stderr?: string;
}

export interface BackgroundServiceRestartResult {
  readonly restartedDaemon: boolean;
  readonly restartedMenubar: boolean;
  readonly restartError?: string;
}

export interface PerformSelfUpdateOptions {
  readonly checkOnly?: boolean;
  readonly version?: string;
  readonly force?: boolean;
  readonly dryRun?: boolean;
  readonly humaHome?: string;
  readonly currentVersion?: string;
  readonly locale?: string | null;
  readonly repo?: string;
  readonly apiBase?: string;
  readonly downloadBase?: string;
  readonly platform?: NodeJS.Platform;
  readonly arch?: string;
  readonly installMethod?: InstallMethod;
  readonly binaryPath?: string;
  readonly execPath?: string;
  readonly argv1?: string;
  readonly env?: Record<string, string | undefined>;
  readonly fetchImpl?: typeof fetch;
  readonly spawnImpl?: (cmd: string[]) => SpawnResultLike;
  readonly restartServices?: boolean;
  readonly restartServicesImpl?: (params: {
    humaHome?: string;
    executablePath: string;
    installMethod: InstallMethod;
    env: Record<string, string | undefined>;
  }) => Promise<BackgroundServiceRestartResult>;
  readonly timeoutMs?: number;
  readonly downloadTimeoutMs?: number;
}

/**
 * Restarts any currently running `huma daemon` and/or `huma bar` background process
 * after a self-update so stale binaries do not linger in memory with old capture/sync logic.
 */
export async function restartBackgroundServicesAfterUpdate(params: {
  humaHome?: string;
  executablePath: string;
  installMethod: InstallMethod;
  env?: Record<string, string | undefined>;
  spawnCommand?: (cmd: string[], env: Record<string, string | undefined>) => SpawnResultLike;
}): Promise<BackgroundServiceRestartResult> {
  const env = params.env ?? process.env;
  const paths = createHumaPaths(params.humaHome ?? env.HUMA_HOME);
  const daemonStatus = getDaemonStatus(paths);
  const menubarStatus = getMenubarStatus(paths);

  if (!daemonStatus.running && !menubarStatus.running) {
    return { restartedDaemon: false, restartedMenubar: false };
  }

  const commandBin =
    params.installMethod === "standalone-binary" ? params.executablePath : "huma";

  const runCmd =
    params.spawnCommand ??
    ((cmd: string[], runEnv: Record<string, string | undefined>): SpawnResultLike => {
      const proc = Bun.spawnSync(cmd, {
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
        env: runEnv,
      });
      return {
        exitCode: proc.exitCode,
        stdout: proc.stdout.toString(),
        stderr: proc.stderr.toString(),
      };
    });

  let restartedDaemon = false;
  let restartedMenubar = false;
  const errors: string[] = [];

  if (daemonStatus.running) {
    try {
      const prevState = readDaemonState(paths);
      await stopDaemonProcess(paths);

      const intervalMs = prevState?.intervalMs ?? 30_000;
      const idleSeconds = prevState?.idleSeconds ?? DEFAULT_DAEMON_IDLE_SECONDS;
      const remoteName = prevState?.remoteName ?? null;
      const autoPush = prevState?.autoPush !== false;

      const args = [
        commandBin,
        "--home",
        paths.home,
        "daemon",
        "start",
        "--interval-ms",
        String(intervalMs),
        "--idle-seconds",
        String(idleSeconds),
        ...(remoteName ? ["--remote", remoteName] : []),
        ...(autoPush ? [] : ["--no-push"]),
      ];
      const res = runCmd(args, env);
      if (res.exitCode !== 0) {
        const detail = (res.stderr || res.stdout || "").trim();
        errors.push(`daemon restart failed (exit ${res.exitCode}${detail ? `: ${detail}` : ""})`);
      } else {
        restartedDaemon = true;
      }
    } catch (err) {
      errors.push(`daemon restart failed: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  if (menubarStatus.running) {
    try {
      await stopMenubarProcess(paths);
      const args = [commandBin, "--home", paths.home, "bar", "start", "--no-daemon"];
      const res = runCmd(args, env);
      if (res.exitCode !== 0) {
        const detail = (res.stderr || res.stdout || "").trim();
        errors.push(`menubar restart failed (exit ${res.exitCode}${detail ? `: ${detail}` : ""})`);
      } else {
        restartedMenubar = true;
      }
    } catch (err) {
      errors.push(`menubar restart failed: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  return {
    restartedDaemon,
    restartedMenubar,
    ...(errors.length > 0 ? { restartError: errors.join("; ") } : {}),
  };
}

export async function performSelfUpdate(
  options?: PerformSelfUpdateOptions,
): Promise<SelfUpdateResult> {
  const env = options?.env ?? process.env;
  const humaHome = options?.humaHome ?? env.HUMA_HOME;
  const currentVersion = options?.currentVersion ?? getCurrentVersion(env);
  const locale = resolveUpdateLocale({ locale: options?.locale, humaHome, env });
  const checkOnly = Boolean(options?.checkOnly);
  const force = Boolean(options?.force);
  const dryRun = Boolean(options?.dryRun);
  const fetchImpl = options?.fetchImpl ?? globalThis.fetch;

  const release = await fetchReleaseInfo({
    repo: options?.repo,
    apiBase: options?.apiBase,
    downloadBase: options?.downloadBase,
    version: options?.version,
    timeoutMs: options?.timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS,
    currentVersion,
    env,
    fetchImpl,
  });

  // Keep local reminder cache in sync when checking the latest release
  if (!options?.version) {
    try {
      writeUpdateCheckCache(buildUpdateCacheFromRelease(release, new Date(), locale), humaHome);
    } catch {
      // Cache persistence is best-effort
    }
  }

  const cmp = compareSemver(release.version, currentVersion);
  const updateAvailable = cmp > 0;
  const isSameVersion = cmp === 0;
  const localizedReleaseNotes = extractLocalizedReleaseNotes(release.body, locale);
  const highlights = extractReleaseHighlights(release.body, 3, locale);

  const installInfo = detectInstallMethod({
    execPath: options?.execPath,
    argv1: options?.argv1,
    env,
    overrideMethod: options?.installMethod,
    overrideBinaryPath: options?.binaryPath,
  });

  const baseResult = {
    updateAvailable,
    currentVersion,
    targetVersion: release.version,
    tagName: release.tagName,
    releaseName: release.name,
    releaseUrl: release.htmlUrl,
    publishedAt: release.publishedAt,
    releaseNotes: release.body,
    localizedReleaseNotes,
    highlights,
    installMethod: installInfo.method,
    executablePath: installInfo.executablePath,
    dryRun,
    forced: force,
    checkOnly,
  };

  if (checkOnly) {
    const command =
      installInfo.method === "bun"
        ? `bun install -g huma-git@${release.version}`
        : installInfo.method === "npm"
          ? `npm install -g huma-git@${release.version}`
          : installInfo.method === "source"
            ? SOURCE_UPDATE_COMMAND
            : undefined;
    return {
      ...baseResult,
      status: "check-only",
      updated: false,
      command,
    };
  }

  // Already up to date (unless --force, or explicit --version targeting another release)
  if ((!options?.version && !updateAvailable && !force) || (options?.version && isSameVersion && !force)) {
    return {
      ...baseResult,
      status: "up-to-date",
      updated: false,
    };
  }

  // Handle source checkout installs
  if (installInfo.method === "source") {
    return {
      ...baseResult,
      status: "manual-required",
      updated: false,
      command: SOURCE_UPDATE_COMMAND,
    };
  }

  // Handle npm / bun global package installs
  if (installInfo.method === "bun" || installInfo.method === "npm") {
    if (!isValidSemver(release.version)) {
      throw new Error(`Refusing package manager update: invalid release version "${release.version}".`);
    }
    const pmArgs = [installInfo.method, "install", "-g", `huma-git@${release.version}`];
    const command = pmArgs.join(" ");
    if (dryRun) {
      return {
        ...baseResult,
        status: "dry-run",
        updated: false,
        command,
      };
    }

    const spawnResult: SpawnResultLike = options?.spawnImpl
      ? options.spawnImpl(pmArgs)
      : (() => {
          const proc = Bun.spawnSync(pmArgs, {
            stdout: "pipe",
            stderr: "pipe",
            env,
          });
          return {
            exitCode: proc.exitCode,
            stdout: proc.stdout.toString(),
            stderr: proc.stderr.toString(),
          };
        })();

    if (spawnResult.exitCode !== 0) {
      const detail = (spawnResult.stderr || spawnResult.stdout || "").trim();
      throw new Error(
        `Command "${command}" failed with exit code ${spawnResult.exitCode}${detail ? `: ${detail}` : ""}.`,
      );
    }

    const shouldRestart =
      options?.restartServices ??
      (options?.restartServicesImpl !== undefined ||
        (options?.fetchImpl === undefined && options?.spawnImpl === undefined));
    const restartInfo: BackgroundServiceRestartResult = shouldRestart
      ? await (options?.restartServicesImpl
          ? options.restartServicesImpl({
              humaHome,
              executablePath: installInfo.executablePath,
              installMethod: installInfo.method,
              env,
            })
          : restartBackgroundServicesAfterUpdate({
              humaHome,
              executablePath: installInfo.executablePath,
              installMethod: installInfo.method,
              env,
            }))
      : { restartedDaemon: false, restartedMenubar: false };

    return {
      ...baseResult,
      status: "updated",
      updated: true,
      command,
      ...(restartInfo.restartedDaemon ? { restartedDaemon: true } : {}),
      ...(restartInfo.restartedMenubar ? { restartedMenubar: true } : {}),
      ...(restartInfo.restartError ? { restartError: restartInfo.restartError } : {}),
    };
  }

  // Standalone compiled binary self-update
  const { assetName } = detectTargetAsset(options?.platform, options?.arch);
  const binaryAsset = release.assets.find((a) => a.name === assetName);
  if (!binaryAsset) {
    const available = release.assets.map((a) => a.name).join(", ");
    throw new Error(
      `Release ${release.tagName} does not contain binary asset "${assetName}"` +
        (available ? ` (available assets: ${available}).` : "."),
    );
  }

  const checksumsAsset = release.assets.find((a) => a.name === "checksums.txt");
  if (!checksumsAsset) {
    throw new Error(
      `Release ${release.tagName} does not contain checksums.txt; refusing unverified binary update.`,
    );
  }

  // Validate target path (must be writable regular file, not a directory) before downloading
  const writableTarget = resolveWritableBinaryTarget(installInfo.executablePath);

  const downloadTimeoutMs = options?.downloadTimeoutMs ?? DEFAULT_DOWNLOAD_TIMEOUT_MS;
  const binaryBytes = await downloadBytes(binaryAsset.browserDownloadUrl, {
    fetchImpl,
    timeoutMs: downloadTimeoutMs,
    currentVersion,
  });

  const actualSha256 = computeSha256(binaryBytes);

  const checksumsBytes = await downloadBytes(checksumsAsset.browserDownloadUrl, {
    fetchImpl,
    timeoutMs: options?.timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS,
    currentVersion,
  });
  const checksumsText = new TextDecoder("utf-8").decode(checksumsBytes);
  const checksumsMap = parseChecksumsFile(checksumsText);
  const expectedSha256 = checksumsMap.get(assetName);
  if (!expectedSha256) {
    throw new Error(`SHA-256 checksum entry for "${assetName}" was not found in checksums.txt.`);
  }
  if (expectedSha256 !== actualSha256) {
    throw new Error(
      `SHA-256 checksum mismatch for ${assetName}: expected ${expectedSha256}, got ${actualSha256}. Aborting update.`,
    );
  }
  const checksumVerified = true;

  if (dryRun) {
    return {
      ...baseResult,
      executablePath: writableTarget,
      status: "dry-run",
      updated: false,
      assetName,
      assetSize: binaryBytes.byteLength,
      sha256: actualSha256,
      checksumVerified,
    };
  }

  writeBinaryAtomically(writableTarget, binaryBytes);

  const shouldRestart =
    options?.restartServices ??
    (options?.restartServicesImpl !== undefined ||
      (options?.fetchImpl === undefined && options?.spawnImpl === undefined));
  const restartInfo: BackgroundServiceRestartResult = shouldRestart
    ? await (options?.restartServicesImpl
        ? options.restartServicesImpl({
            humaHome,
            executablePath: writableTarget,
            installMethod: installInfo.method,
            env,
          })
        : restartBackgroundServicesAfterUpdate({
            humaHome,
            executablePath: writableTarget,
            installMethod: installInfo.method,
            env,
          }))
    : { restartedDaemon: false, restartedMenubar: false };

  return {
    ...baseResult,
    executablePath: writableTarget,
    status: "updated",
    updated: true,
    assetName,
    assetSize: binaryBytes.byteLength,
    sha256: actualSha256,
    checksumVerified,
    ...(restartInfo.restartedDaemon ? { restartedDaemon: true } : {}),
    ...(restartInfo.restartedMenubar ? { restartedMenubar: true } : {}),
    ...(restartInfo.restartError ? { restartError: restartInfo.restartError } : {}),
  };
}

// ---------------------------------------------------------------------------
// Human-readable output formatting for `huma update`
// ---------------------------------------------------------------------------

function formatAssetSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
}

function formatDateShort(iso: string | null): string {
  if (!iso) return "";
  const datePart = iso.slice(0, 10);
  return /^\d{4}-\d{2}-\d{2}$/.test(datePart) ? ` (${datePart})` : "";
}

export function formatSelfUpdateOutput(
  result: SelfUpdateResult,
  locale: UpdateLocale = getLocale(),
): string {
  const lines: string[] = [];
  const current = result.currentVersion;
  const latest = result.targetVersion;
  const dateSuffix = formatDateShort(result.publishedAt);

  if (result.status === "updated") {
    const headline =
      result.installMethod === "bun" || result.installMethod === "npm"
        ? translateUpdate("packageManagerUpdated", locale, {
            method: result.installMethod,
            current,
            latest,
          })
        : translateUpdate("updatedSuccess", locale, { current, latest });
    lines.push(pc.green(pc.bold(headline)));
  } else if (result.status === "dry-run") {
    lines.push(pc.cyan(pc.bold(translateUpdate("dryRunReady", locale, { current, latest }))));
  } else if (result.status === "up-to-date") {
    lines.push(pc.green(translateUpdate("alreadyUpToDate", locale, { current, latest })));
    lines.push(`  ${pc.dim(translateUpdate("runWithForce", locale))}`);
    return lines.join("\n");
  } else if (result.status === "manual-required") {
    const headline = result.updateAvailable
      ? pc.yellow(pc.bold(`${translateUpdate("updateAvailable", locale, { current, latest })}${dateSuffix}`))
      : pc.cyan(pc.bold(`huma v${current} -> v${latest}${dateSuffix}`));
    lines.push(headline);
  } else {
    // check-only
    if (result.updateAvailable) {
      lines.push(
        pc.yellow(pc.bold(`${translateUpdate("updateAvailable", locale, { current, latest })}${dateSuffix}`)),
      );
    } else {
      lines.push(
        pc.green(`${translateUpdate("alreadyUpToDate", locale, { current, latest })}${dateSuffix}`),
      );
    }
  }

  // Details block
  if (result.status === "updated" || result.status === "dry-run") {
    if (result.installMethod === "standalone-binary") {
      lines.push(`  ${translateUpdate("binaryLabel", locale)} ${pc.bold(result.executablePath)}`);
      if (result.assetName) {
        const sizePart = result.assetSize !== undefined ? ` (${formatAssetSize(result.assetSize)})` : "";
        lines.push(`  ${translateUpdate("assetLabel", locale)} ${result.assetName}${pc.dim(sizePart)}`);
      }
      if (result.sha256 && result.checksumVerified) {
        const shortHash = `${result.sha256.slice(0, 16)}...`;
        const checksumText = pc.green(translateUpdate("checksumVerified", locale, { hash: shortHash }));
        lines.push(`  ${translateUpdate("checksumLabel", locale)} ${checksumText}`);
      }
    } else if (result.command) {
      lines.push(`  ${translateUpdate("commandLabel", locale)} ${pc.cyan(result.command)}`);
    }
  } else {
    lines.push(
      `  ${translateUpdate("installMethodLabel", locale)} ${pc.cyan(result.installMethod)} ${pc.dim(`(${result.executablePath})`)}`,
    );
  }

  if (result.releaseUrl) {
    lines.push(`  ${translateUpdate("releaseLabel", locale)} ${pc.dim(result.releaseUrl)}`);
  }

  if (result.restartedDaemon || result.restartedMenubar) {
    const restarted = [
      ...(result.restartedDaemon ? ["daemon"] : []),
      ...(result.restartedMenubar ? ["menubar"] : []),
    ].join(" + ");
    lines.push(`  ${pc.green(`Restarted running ${restarted} with v${latest}.`)}`);
  }
  if (result.restartError) {
    lines.push(
      `  ${pc.yellow(`Warning: ${result.restartError}. Run "huma daemon stop && huma daemon start" manually.`)}`,
    );
  }

  if (result.status === "manual-required" && result.command) {
    lines.push("");
    lines.push(`  ${translateUpdate("manualSourceNotice", locale)}`);
    lines.push(`    ${pc.cyan(result.command)}`);
  }

  // Always show What's New release notes on update, dry-run, manual-required, or check-only
  lines.push("");
  lines.push(pc.bold(translateUpdate("whatsNewHeader", locale, { tag: result.tagName })));
  lines.push(formatReleaseNotesForTerminal(result.releaseNotes, { locale, indent: "  " }));

  if (result.status === "check-only" && result.updateAvailable) {
    lines.push("");
    if (result.command && result.installMethod === "source") {
      lines.push(`  ${translateUpdate("manualSourceNotice", locale)}`);
      lines.push(`    ${pc.cyan(result.command)}`);
    } else {
      lines.push(pc.cyan(translateUpdate("runToUpgrade", locale, { tag: result.tagName })));
    }
  }

  return lines.join("\n");
}
