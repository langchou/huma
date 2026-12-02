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
import {
  clearScutilProxyCache,
  DEFAULT_DOWNLOAD_IDLE_STALL_MS,
  downloadBytesResilient,
  LOOPBACK_HOSTS,
  parseScutilProxyOutput,
  readUpdatePreferences,
  type ResolvedProxy,
  resilientFetchWithRedirects,
  resolveProxyForUrl,
  rewriteUrlWithMirror,
  type ScutilProxyConfig,
  shouldBypassProxy,
  type UpdatePreferences,
  validateMirrorUrl,
  validateProxyUrl,
} from "./update-network.ts";
import {
  createDownloadProgressReporter,
  type DownloadProgressSnapshot,
  formatDownloadProgressLine,
  formatMegabytes,
  formatTransferRate,
  RollingSpeedTracker,
} from "./update-progress.ts";

export {
  clearScutilProxyCache,
  createDownloadProgressReporter,
  DEFAULT_DOWNLOAD_IDLE_STALL_MS,
  type DownloadProgressSnapshot,
  formatDownloadProgressLine,
  formatMegabytes,
  formatTransferRate,
  parseScutilProxyOutput,
  readUpdatePreferences,
  type ResolvedProxy,
  resolveProxyForUrl,
  rewriteUrlWithMirror,
  RollingSpeedTracker,
  type ScutilProxyConfig,
  shouldBypassProxy,
  type UpdatePreferences,
  validateMirrorUrl,
  validateProxyUrl,
};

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
  readonly sha256?: string;
}

export interface RecentReleaseNotesByLocale {
  readonly en: string;
  readonly "zh-CN": string;
}

export interface RecentReleaseInfo {
  readonly version: string;
  readonly tag: string;
  readonly date?: string;
  readonly notesByLocale: RecentReleaseNotesByLocale;
}

export type ReleaseNotesCategoryKey = "features" | "improvements" | "fixes" | "security";

export interface AggregatedReleaseBullet {
  readonly text: string;
  readonly version: string;
  readonly tag: string;
}

export interface AggregatedReleaseSection {
  readonly key: ReleaseNotesCategoryKey;
  readonly title: string;
  readonly items: readonly AggregatedReleaseBullet[];
}

export interface AggregatedReleaseNotes {
  readonly currentVersion: string;
  readonly targetVersion: string;
  readonly stackedCount: number;
  readonly firstNewVersion: string | null;
  readonly latestVersion: string | null;
  readonly versionSpan: string | null;
  readonly releases: readonly RecentReleaseInfo[];
  readonly sections: readonly AggregatedReleaseSection[];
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
  readonly checksumsFile?: string;
  readonly recentReleases?: readonly RecentReleaseInfo[];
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
  readonly stackedCount?: number;
  readonly firstNewVersion?: string;
  readonly versionSpan?: string;
  readonly aggregatedSections?: readonly AggregatedReleaseSection[];
  readonly installMethod: InstallMethod;
  readonly executablePath: string;
  readonly assetName?: string;
  readonly assetSize?: number;
  readonly sha256?: string;
  readonly checksumVerified?: boolean;
  readonly command?: string;
  readonly restartedDaemon?: boolean;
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
  | "packageManagerUpdated"
  | "networkErrorHint";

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
  networkErrorHint: "update.error.networkHint",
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
// Multi-version release notes aggregation (Magpie-style What's New)
// ---------------------------------------------------------------------------

const RELEASE_CATEGORY_ORDER: readonly ReleaseNotesCategoryKey[] = [
  "features",
  "improvements",
  "fixes",
  "security",
];

const RELEASE_CATEGORY_TITLES: Record<UpdateLocale, Record<ReleaseNotesCategoryKey, string>> = {
  en: {
    features: "Features",
    improvements: "Improvements",
    fixes: "Bug Fixes",
    security: "Security",
  },
  "zh-CN": {
    features: "新功能",
    improvements: "改进与优化",
    fixes: "问题修复",
    security: "安全增强",
  },
};

function classifyReleaseNotesHeading(headingText: string): ReleaseNotesCategoryKey | null {
  const cleaned = stripInlineMarkdown(headingText)
    .replace(/[:：]+$/, "")
    .trim()
    .toLowerCase();
  if (!cleaned) {
    return null;
  }
  if (/(?:security|vuln|cve|hardening|安全|加固|防护)/i.test(cleaned)) {
    return "security";
  }
  if (/(?:bug\s*fix|fixes|fix|hotfix|regression|修复|问题修复|缺陷)/i.test(cleaned)) {
    return "fixes";
  }
  if (/(?:improv|optimiz|perf|performance|refactor|enhance|chore|polish|改进|优化|性能|增强|调整)/i.test(cleaned)) {
    return "improvements";
  }
  if (/(?:feat|feature|new\s+feature|added|新功能|新增特性|新增功能|特性)/i.test(cleaned)) {
    return "features";
  }
  return null;
}

function classifyReleaseBulletCategory(bulletText: string): ReleaseNotesCategoryKey {
  const boldLeadMatch = /^\s*(?:\*\*([^*]+)\*\*|__([^_]+)__)/.exec(bulletText);
  const lead = stripInlineMarkdown((boldLeadMatch?.[1] ?? boldLeadMatch?.[2] ?? bulletText).trim());
  const normalizedLead = lead.toLowerCase();

  if (
    /^(?:sec(?:urity)?(?:\([^)]*\))?:|harden(?:ed|ing)?\b|security\b)/.test(normalizedLead) ||
    /(?:security|hardening|vulnerability|cve-|防注入|安全增强|安全加固|安全与|漏洞)/i.test(lead)
  ) {
    return "security";
  }

  if (
    /^(?:fix(?:ed|es)?(?:\([^)]*\))?:|bug\s*fix\b|hotfix\b|repair(?:ed)?\b|resolve(?:d)?\b|修复|修正|解决)/.test(
      normalizedLead,
    ) ||
    /\b(?:bug\s*fix(?:es)?|regression|crash(?:es)?|fixed)\b/i.test(lead)
  ) {
    return "fixes";
  }

  if (
    /^(?:perf|refactor|improv|optimiz|clean(?:up)?|dedup|polish|redesign|adaptive|resilient|parallel|faster|upgrade(?:d)?|compact|改进|优化|提速|加速|精简|重构|自适应|去重|并行|高可靠)/i.test(
      normalizedLead,
    ) ||
    /(?:improvements?|optimization|cleanup|deduplication|faster|resilient|redesigned|性能优化|精简|去重|提速)/i.test(
      lead,
    )
  ) {
    return "improvements";
  }

  return "features";
}

function extractCategorizedBulletsFromRelease(
  release: RecentReleaseInfo,
  locale: UpdateLocale,
): Array<{ category: ReleaseNotesCategoryKey; bullet: AggregatedReleaseBullet }> {
  const rawLocaleNotes =
    locale === "zh-CN"
      ? release.notesByLocale["zh-CN"] || release.notesByLocale.en
      : release.notesByLocale.en || release.notesByLocale["zh-CN"];
  const localized = extractLocalizedReleaseNotes(rawLocaleNotes, locale) || rawLocaleNotes.trim();
  if (!localized) {
    return [];
  }

  const results: Array<{ category: ReleaseNotesCategoryKey; bullet: AggregatedReleaseBullet }> = [];
  const fallbackLines: Array<{ category: ReleaseNotesCategoryKey; bullet: AggregatedReleaseBullet }> = [];

  let inCodeFence = false;
  let fenceChar = "";
  let activeHeadingCategory: ReleaseNotesCategoryKey | null = null;

  for (const rawLine of localized.split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    const fenceMatch = /^(`{3,}|~{3,})/.exec(trimmed);
    if (fenceMatch) {
      const marker = fenceMatch[1]![0]!;
      if (!inCodeFence) {
        inCodeFence = true;
        fenceChar = marker;
      } else if (marker === fenceChar) {
        inCodeFence = false;
        fenceChar = "";
      }
      continue;
    }
    if (inCodeFence || !trimmed || /^[-*_]{3,}$/.test(trimmed)) {
      continue;
    }

    const headingMatch = /^#{1,6}\s+(.+)$/.exec(trimmed);
    if (headingMatch) {
      activeHeadingCategory = classifyReleaseNotesHeading(headingMatch[1]!);
      continue;
    }

    const bulletMatch = /^\s*(?:[-*+]|\d+\.)\s+(.+)$/.exec(rawLine);
    if (bulletMatch) {
      const text = bulletMatch[1]!.trim();
      if (text) {
        const category = activeHeadingCategory ?? classifyReleaseBulletCategory(text);
        results.push({
          category,
          bullet: { text, version: release.version, tag: release.tag },
        });
      }
      continue;
    }

    const category = activeHeadingCategory ?? classifyReleaseBulletCategory(trimmed);
    fallbackLines.push({
      category,
      bullet: { text: trimmed, version: release.version, tag: release.tag },
    });
  }

  return results.length > 0 ? results : fallbackLines;
}

/**
 * Pure helper that collects all releases satisfying `currentVersion < v <= targetVersion`,
 * groups bullets into canonical localized categories (`Features`/`新功能`, `Improvements`/`改进与优化`,
 * `Bug Fixes`/`问题修复`, `Security`/`安全增强`), and tags each bullet with its originating `vX.Y.Z`.
 */
export function aggregateReleaseNotesBetween(
  recentReleases: readonly RecentReleaseInfo[] | undefined,
  currentVersion: string,
  targetVersion: string,
  locale: UpdateLocale = getLocale(),
): AggregatedReleaseNotes {
  const normalizedCurrent = normalizeVersion(currentVersion);
  const normalizedTarget = normalizeVersion(targetVersion);

  if (
    !recentReleases ||
    recentReleases.length === 0 ||
    !isValidSemver(normalizedCurrent) ||
    !isValidSemver(normalizedTarget)
  ) {
    return {
      currentVersion: normalizedCurrent,
      targetVersion: normalizedTarget,
      stackedCount: 0,
      firstNewVersion: null,
      latestVersion: null,
      versionSpan: null,
      releases: [],
      sections: [],
    };
  }

  const seenVersions = new Set<string>();
  const matching: RecentReleaseInfo[] = [];

  for (const rel of recentReleases) {
    const versionCandidate = (rel.version || rel.tag || "").trim();
    if (!versionCandidate || !isValidSemver(versionCandidate)) {
      continue;
    }
    const ver = normalizeVersion(versionCandidate);
    if (seenVersions.has(ver)) {
      continue;
    }
    if (compareSemver(ver, normalizedCurrent) > 0 && compareSemver(ver, normalizedTarget) <= 0) {
      seenVersions.add(ver);
      matching.push({
        version: ver,
        tag: rel.tag?.trim() ? toReleaseTag(rel.tag.trim()) : toReleaseTag(ver),
        ...(rel.date ? { date: rel.date } : {}),
        notesByLocale: rel.notesByLocale,
      });
    }
  }

  matching.sort((a, b) => compareSemver(b.version, a.version));

  const stackedCount = matching.length;
  const latestVersion = stackedCount > 0 ? matching[0]!.version : null;
  const firstNewVersion = stackedCount > 0 ? matching[stackedCount - 1]!.version : null;
  const versionSpan =
    stackedCount === 0
      ? null
      : stackedCount === 1
        ? `v${latestVersion}`
        : locale === "zh-CN"
          ? `v${firstNewVersion} – v${latestVersion}`
          : `v${firstNewVersion} - v${latestVersion}`;

  const buckets: Record<ReleaseNotesCategoryKey, AggregatedReleaseBullet[]> = {
    features: [],
    improvements: [],
    fixes: [],
    security: [],
  };

  for (const rel of matching) {
    for (const { category, bullet } of extractCategorizedBulletsFromRelease(rel, locale)) {
      buckets[category].push(bullet);
    }
  }

  const titles = RELEASE_CATEGORY_TITLES[locale];
  const sections: AggregatedReleaseSection[] = [];
  for (const key of RELEASE_CATEGORY_ORDER) {
    if (buckets[key].length > 0) {
      sections.push({
        key,
        title: titles[key],
        items: buckets[key],
      });
    }
  }

  return {
    currentVersion: normalizedCurrent,
    targetVersion: normalizedTarget,
    stackedCount,
    firstNewVersion,
    latestVersion,
    versionSpan,
    releases: matching,
    sections,
  };
}

export function formatMultiVersionWhatsNewHeader(params: {
  readonly currentVersion: string;
  readonly targetVersion: string;
  readonly stackedCount: number;
  readonly versionSpan: string;
  readonly locale?: UpdateLocale;
}): string {
  const locale = params.locale ?? getLocale();
  const current = normalizeVersion(params.currentVersion);
  const target = normalizeVersion(params.targetVersion);
  if (locale === "zh-CN") {
    return `更新内容（v${current} -> v${target} · ${params.stackedCount} 个版本 · ${params.versionSpan}）：`;
  }
  return `What's New (v${current} -> v${target} · ${params.stackedCount} releases: ${params.versionSpan}):`;
}

export function formatAggregatedReleaseNotesForTerminal(
  sections: readonly AggregatedReleaseSection[],
  options?: { locale?: UpdateLocale; indent?: string },
): string {
  const locale = options?.locale ?? getLocale();
  const indent = options?.indent ?? "  ";
  if (sections.length === 0) {
    return `${indent}${pc.dim(translateUpdate("noReleaseNotes", locale))}`;
  }

  const out: string[] = [];
  for (let i = 0; i < sections.length; i += 1) {
    const section = sections[i]!;
    if (i > 0) {
      out.push("");
    }
    out.push(`${indent}${pc.bold(pc.cyan(section.title))} ${pc.dim(`(${section.items.length})`)}`);
    for (const item of section.items) {
      out.push(`${indent}  ${pc.dim("-")} ${styleInlineMarkdown(item.text)} ${pc.dim(item.tag)}`);
    }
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
  readonly manifestUrl?: string;
  readonly version?: string;
  readonly timeoutMs?: number;
  readonly token?: string;
  readonly currentVersion?: string;
  readonly locale?: string | null;
  readonly humaHome?: string;
  readonly mirror?: string;
  readonly proxy?: string;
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

interface ReleaseManifestAssetPayload {
  url?: unknown;
  size?: unknown;
  sha256?: unknown;
  contentType?: unknown;
}

interface ReleaseManifestPayload {
  schemaVersion?: unknown;
  version?: unknown;
  tag?: unknown;
  name?: unknown;
  publishedAt?: unknown;
  releaseUrl?: unknown;
  notes?: unknown;
  notesByLocale?: unknown;
  checksumsFile?: unknown;
  assets?: unknown;
  recentReleases?: unknown;
}

const REPO_SLUG_REGEX = /^[A-Za-z0-9._-]+\/[A-Za-z0-9._-]+$/;
const SAFE_CHECKSUMS_FILENAME_REGEX = /^[A-Za-z0-9._-]+$/;
const SHA256_HEX_REGEX = /^[0-9a-fA-F]{64}$/;
const CANONICAL_GITHUB_ASSET_HOSTS = new Set([
  "github.com",
  "objects.githubusercontent.com",
  "release-assets.githubusercontent.com",
  "api.github.com",
]);

function validateManifestAssetUrl(urlString: string, assetName: string, manifestUrl: string): string {
  const parsed = validateReleaseUrl(urlString, `release manifest asset "${assetName}"`);
  if (parsed.username.length > 0 || parsed.password.length > 0) {
    throw new Error(
      `Refusing release manifest asset "${assetName}" URL with embedded credentials from ${manifestUrl}.`,
    );
  }
  const hostname = parsed.hostname.toLowerCase();
  if (!CANONICAL_GITHUB_ASSET_HOSTS.has(hostname) && !LOOPBACK_HOSTS.has(hostname)) {
    throw new Error(
      `Refusing untrusted release manifest asset host "${hostname}" for "${assetName}" from ${manifestUrl}.`,
    );
  }
  return parsed.href;
}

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

async function fetchWithSafeRedirects(
  urlString: string,
  options: {
    label: string;
    headers: Record<string, string>;
    timeoutMs: number;
    fetchImpl?: typeof fetch;
    env?: Record<string, string | undefined>;
    updateProxy?: string;
    locale: UpdateLocale;
  },
): Promise<Response> {
  return resilientFetchWithRedirects(urlString, {
    label: options.label,
    headers: options.headers,
    timeoutMs: options.timeoutMs,
    fetchImpl: options.fetchImpl,
    env: options.env,
    updateProxy: options.updateProxy,
    validateUrl: validateReleaseUrl,
    networkErrorHint: translateUpdate("networkErrorHint", options.locale),
  });
}

function isGitHubApiHost(urlString: string): boolean {
  try {
    const parsed = new URL(urlString);
    return parsed.protocol === "https:" && parsed.hostname.toLowerCase() === "api.github.com";
  } catch {
    return false;
  }
}

export function buildDefaultManifestUrl(repo: string, requestedTag?: string): string {
  const safeRepo = validateRepoSlug(repo);
  if (requestedTag) {
    return `https://github.com/${safeRepo}/releases/download/${encodeURIComponent(requestedTag)}/latest.json`;
  }
  return `https://github.com/${safeRepo}/releases/latest/download/latest.json`;
}

function synthesizeBilingualNotesFromMap(rawMap: unknown): string {
  if (!rawMap || typeof rawMap !== "object" || Array.isArray(rawMap)) {
    return "";
  }
  const record = rawMap as Record<string, unknown>;
  const enNotes = typeof record.en === "string" ? record.en.trim() : "";
  const zhNotes = typeof record["zh-CN"] === "string" ? record["zh-CN"].trim() : "";
  const sections: string[] = [];
  if (enNotes) {
    sections.push(`<!-- lang:en -->\n${enNotes}\n<!-- /lang:en -->`);
  }
  if (zhNotes) {
    sections.push(`<!-- lang:zh-CN -->\n${zhNotes}\n<!-- /lang:zh-CN -->`);
  }
  return sections.join("\n\n");
}

function resolveChecksumsFilename(raw: unknown): string {
  if (
    typeof raw === "string" &&
    SAFE_CHECKSUMS_FILENAME_REGEX.test(raw.trim()) &&
    raw.trim() !== "." &&
    raw.trim() !== ".."
  ) {
    return raw.trim();
  }
  return "SHA256SUMS";
}

function parseRecentReleasesPayload(raw: unknown): RecentReleaseInfo[] {
  if (!Array.isArray(raw)) {
    return [];
  }
  const seen = new Set<string>();
  const entries: RecentReleaseInfo[] = [];

  for (const item of raw) {
    if (!item || typeof item !== "object" || Array.isArray(item)) {
      continue;
    }
    const record = item as Record<string, unknown>;
    const rawTag = typeof record.tag === "string" ? record.tag.trim() : "";
    const rawVersion = typeof record.version === "string" ? record.version.trim() : "";
    const versionCandidate = rawVersion || rawTag;
    if (!versionCandidate || !isValidSemver(versionCandidate)) {
      continue;
    }
    if (rawTag && !isValidSemver(rawTag)) {
      continue;
    }
    const version = normalizeVersion(versionCandidate);
    if (rawTag && normalizeVersion(rawTag) !== version) {
      continue;
    }
    if (seen.has(version)) {
      continue;
    }
    seen.add(version);

    const tag = rawTag ? toReleaseTag(rawTag) : toReleaseTag(version);
    const date =
      typeof record.date === "string" && record.date.trim().length > 0
        ? record.date.trim()
        : undefined;

    let enNotes = "";
    let zhNotes = "";
    if (record.notesByLocale && typeof record.notesByLocale === "object" && !Array.isArray(record.notesByLocale)) {
      const map = record.notesByLocale as Record<string, unknown>;
      enNotes = typeof map.en === "string" ? map.en.trim() : "";
      zhNotes =
        typeof map["zh-CN"] === "string"
          ? map["zh-CN"].trim()
          : typeof map.zh === "string"
            ? map.zh.trim()
            : "";
    } else if (typeof record.notes === "string" && record.notes.trim().length > 0) {
      enNotes = extractLocalizedReleaseNotes(record.notes, "en");
      zhNotes = extractLocalizedReleaseNotes(record.notes, "zh-CN");
    }

    entries.push({
      version,
      tag,
      ...(date ? { date } : {}),
      notesByLocale: {
        en: enNotes || zhNotes,
        "zh-CN": zhNotes || enNotes,
      },
    });
  }

  entries.sort((a, b) => compareSemver(b.version, a.version));
  return entries;
}

/**
 * Pure parser for static `latest.json` release manifests produced by CI.
 */
export function parseReleaseManifest(
  rawPayload: unknown,
  context: {
    readonly repo: string;
    readonly downloadBase?: string;
    readonly manifestUrl: string;
  },
): ReleaseInfo {
  if (!rawPayload || typeof rawPayload !== "object" || Array.isArray(rawPayload)) {
    throw new Error(`Invalid release manifest returned by ${context.manifestUrl}: expected JSON object.`);
  }
  const payload = rawPayload as ReleaseManifestPayload;

  if (payload.schemaVersion !== undefined && payload.schemaVersion !== 1) {
    throw new Error(
      `Unsupported release manifest schemaVersion "${String(payload.schemaVersion)}" from ${context.manifestUrl}.`,
    );
  }

  const rawTag = typeof payload.tag === "string" ? payload.tag.trim() : "";
  const rawVersion = typeof payload.version === "string" ? payload.version.trim() : "";
  if (!rawTag && !rawVersion) {
    throw new Error(`Invalid release manifest returned by ${context.manifestUrl}: missing version/tag.`);
  }

  const versionCandidate = rawVersion || rawTag;
  if (!isValidSemver(versionCandidate)) {
    throw new Error(
      `Invalid release manifest version "${versionCandidate}" returned by ${context.manifestUrl}.`,
    );
  }
  if (rawTag && !isValidSemver(rawTag)) {
    throw new Error(`Invalid release manifest tag "${rawTag}" returned by ${context.manifestUrl}.`);
  }
  const version = normalizeVersion(versionCandidate);
  if (rawTag && normalizeVersion(rawTag) !== version) {
    throw new Error(
      `Mismatched release manifest version "${version}" and tag "${rawTag}" from ${context.manifestUrl}.`,
    );
  }

  const tagName = rawTag ? toReleaseTag(rawTag) : toReleaseTag(version);
  const name =
    typeof payload.name === "string" && payload.name.trim().length > 0 ? payload.name.trim() : tagName;
  const notesRaw = typeof payload.notes === "string" ? payload.notes.trim() : "";
  const body = notesRaw.length > 0 ? notesRaw : synthesizeBilingualNotesFromMap(payload.notesByLocale);
  const publishedAt =
    typeof payload.publishedAt === "string" && payload.publishedAt.trim().length > 0
      ? payload.publishedAt.trim()
      : null;

  const fallbackHtmlUrl = `https://github.com/${context.repo}/releases/tag/${encodeURIComponent(tagName)}`;
  let htmlUrl = fallbackHtmlUrl;
  if (typeof payload.releaseUrl === "string" && payload.releaseUrl.trim().length > 0) {
    const candidateHtmlUrl = payload.releaseUrl.trim();
    try {
      validateReleaseUrl(candidateHtmlUrl, "release page");
      htmlUrl = candidateHtmlUrl;
    } catch {
      htmlUrl = fallbackHtmlUrl;
    }
  }

  const checksumsFile = resolveChecksumsFilename(payload.checksumsFile);
  const assets: ReleaseAsset[] = [];

  if (payload.assets && typeof payload.assets === "object" && !Array.isArray(payload.assets)) {
    for (const [rawName, rawEntry] of Object.entries(payload.assets as Record<string, unknown>)) {
      const assetName = rawName.trim();
      if (!assetName || !rawEntry || typeof rawEntry !== "object" || Array.isArray(rawEntry)) {
        continue;
      }
      const entry = rawEntry as ReleaseManifestAssetPayload;
      const originalUrl = typeof entry.url === "string" ? entry.url.trim() : "";
      const browserDownloadUrl = context.downloadBase
        ? `${context.downloadBase}/${encodeURIComponent(assetName)}`
        : originalUrl
          ? validateManifestAssetUrl(originalUrl, assetName, context.manifestUrl)
          : "";
      if (!browserDownloadUrl) {
        continue;
      }
      const sha256 =
        typeof entry.sha256 === "string" && SHA256_HEX_REGEX.test(entry.sha256.trim())
          ? entry.sha256.trim().toLowerCase()
          : undefined;
      assets.push({
        name: assetName,
        browserDownloadUrl,
        size: typeof entry.size === "number" && Number.isFinite(entry.size) && entry.size >= 0 ? entry.size : 0,
        contentType:
          typeof entry.contentType === "string" && entry.contentType.trim()
            ? entry.contentType.trim()
            : "application/octet-stream",
        ...(sha256 !== undefined ? { sha256 } : {}),
      });
    }
  }

  if (!assets.some((a) => a.name === checksumsFile)) {
    let checksumsUrl: string;
    if (context.downloadBase) {
      checksumsUrl = `${context.downloadBase}/${encodeURIComponent(checksumsFile)}`;
    } else {
      let parsedManifestUrl: URL | null = null;
      try {
        parsedManifestUrl = new URL(context.manifestUrl);
      } catch {
        parsedManifestUrl = null;
      }
      if (parsedManifestUrl && parsedManifestUrl.hostname.toLowerCase() === "github.com") {
        checksumsUrl = `https://github.com/${context.repo}/releases/download/${encodeURIComponent(tagName)}/${encodeURIComponent(checksumsFile)}`;
      } else if (parsedManifestUrl) {
        checksumsUrl = validateManifestAssetUrl(
          new URL(encodeURIComponent(checksumsFile), parsedManifestUrl).href,
          checksumsFile,
          context.manifestUrl,
        );
      } else {
        checksumsUrl = `https://github.com/${context.repo}/releases/download/${encodeURIComponent(tagName)}/${encodeURIComponent(checksumsFile)}`;
      }
    }
    assets.push({
      name: checksumsFile,
      browserDownloadUrl: checksumsUrl,
      size: 0,
      contentType: "text/plain",
    });
  }

  const recentReleases = parseRecentReleasesPayload(payload.recentReleases);

  return {
    tagName,
    version,
    name,
    body,
    publishedAt,
    htmlUrl,
    prerelease: parseSemver(version).prerelease.length > 0,
    assets,
    checksumsFile,
    ...(recentReleases.length > 0 ? { recentReleases } : {}),
  };
}

function resolveEffectiveUpdatePreferences(options?: {
  humaHome?: string;
  mirror?: string;
  proxy?: string;
  env?: Record<string, string | undefined>;
}): { readonly mirror?: string; readonly proxy?: string } {
  const env = options?.env ?? process.env;
  const humaHome = options?.humaHome ?? env.HUMA_HOME;
  const fromConfig = readUpdatePreferences(humaHome);

  const rawMirror = options?.mirror ?? env.HUMA_UPDATE_MIRROR ?? fromConfig.mirror;
  const mirror = typeof rawMirror === "string" && rawMirror.trim().length > 0 ? rawMirror.trim() : undefined;

  const rawProxy = options?.proxy ?? env.HUMA_UPDATE_PROXY ?? fromConfig.proxy;
  const proxy = typeof rawProxy === "string" && rawProxy.trim().length > 0 ? rawProxy.trim() : undefined;

  return {
    ...(mirror !== undefined ? { mirror } : {}),
    ...(proxy !== undefined ? { proxy } : {}),
  };
}

async function tryFetchReleaseManifest(params: {
  readonly manifestUrl: string;
  readonly repo: string;
  readonly requestedTag?: string;
  readonly downloadBase?: string;
  readonly timeoutMs: number;
  readonly currentVersion: string;
  readonly locale: UpdateLocale;
  readonly env: Record<string, string | undefined>;
  readonly updateProxy?: string;
  readonly fetchImpl?: typeof fetch;
}): Promise<ReleaseInfo | null> {
  // Security invariant: NEVER route integrity metadata (latest.json) through a third-party mirror.
  // Always fetch directly from canonical github.com (or explicit test manifestUrl).
  validateReleaseUrl(params.manifestUrl, "release manifest");

  const headers: Record<string, string> = {
    Accept: "application/json",
    "User-Agent": `huma-cli/${params.currentVersion}`,
  };

  try {
    const response = await fetchWithSafeRedirects(params.manifestUrl, {
      label: "release manifest",
      headers,
      timeoutMs: params.timeoutMs,
      fetchImpl: params.fetchImpl,
      env: params.env,
      updateProxy: params.updateProxy,
      locale: params.locale,
    });
    if (!response.ok) {
      return null;
    }
    const rawJson = (await response.json()) as unknown;
    const parsed = parseReleaseManifest(rawJson, {
      repo: params.repo,
      downloadBase: params.downloadBase,
      manifestUrl: params.manifestUrl,
    });
    if (params.requestedTag && normalizeVersion(parsed.version) !== normalizeVersion(params.requestedTag)) {
      return null;
    }
    return parsed;
  } catch {
    // Fall through to GitHub API fallback
    return null;
  }
}

export async function fetchReleaseInfo(options?: FetchReleaseOptions): Promise<ReleaseInfo> {
  const env = options?.env ?? process.env;
  const repo = validateRepoSlug(options?.repo ?? env.HUMA_REPO ?? DEFAULT_HUMA_REPO);
  const hasCustomApiBase = Boolean(options?.apiBase ?? env.HUMA_RELEASES_API_URL);
  const apiBase = (options?.apiBase ?? env.HUMA_RELEASES_API_URL ?? DEFAULT_GITHUB_API_BASE)
    .trim()
    .replace(/\/+$/, "");
  validateReleaseUrl(apiBase, "releases API base");

  const downloadBaseRaw = options?.downloadBase ?? env.HUMA_RELEASES_DOWNLOAD_BASE;
  const downloadBase = downloadBaseRaw?.trim() ? downloadBaseRaw.trim().replace(/\/+$/, "") : undefined;
  if (downloadBase) {
    validateReleaseUrl(downloadBase, "releases download base");
  }

  const explicitManifestRaw =
    options?.manifestUrl ?? env.HUMA_RELEASES_MANIFEST_URL ?? env.HUMA_LATEST_MANIFEST_URL;
  const explicitManifestUrl = explicitManifestRaw?.trim() ? explicitManifestRaw.trim() : undefined;
  if (explicitManifestUrl) {
    validateReleaseUrl(explicitManifestUrl, "release manifest");
  }

  const timeoutMs = options?.timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS;
  const fetchImpl = options?.fetchImpl;
  const isDefaultFetch = !fetchImpl || fetchImpl === globalThis.fetch;
  const currentVersion = options?.currentVersion ?? getCurrentVersion(env);
  const locale = resolveUpdateLocale({ locale: options?.locale, humaHome: options?.humaHome, env });
  const prefs = resolveEffectiveUpdatePreferences({
    humaHome: options?.humaHome,
    mirror: options?.mirror,
    proxy: options?.proxy,
    env,
  });

  let requestedTag: string | undefined;
  if (options?.version !== undefined) {
    const trimmedVersion = options.version.trim();
    if (!isValidSemver(trimmedVersion)) {
      throw new Error(
        `Invalid release version "${options.version}": expected a valid semver tag such as v0.2.7.`,
      );
    }
    requestedTag = toReleaseTag(trimmedVersion);
  }

  const defaultManifestUrl = buildDefaultManifestUrl(repo, requestedTag);
  const manifestUrlToTry = explicitManifestUrl ?? defaultManifestUrl;

  // Prefer rate-limit-free `latest.json` manifest when using default GitHub host (or explicit manifestUrl).
  // Falls back cleanly to GitHub Releases API when 404 (e.g. older releases like v0.2.6) or unavailable.
  const shouldTryManifestFirst = Boolean(explicitManifestUrl) || (!hasCustomApiBase && isDefaultFetch);
  let triedManifest = false;
  if (shouldTryManifestFirst) {
    triedManifest = true;
    const manifestRelease = await tryFetchReleaseManifest({
      manifestUrl: manifestUrlToTry,
      repo,
      requestedTag,
      downloadBase,
      timeoutMs: timeoutMs <= 2_500 ? Math.max(400, Math.floor(timeoutMs * 0.6)) : Math.min(timeoutMs, 10_000),
      currentVersion,
      locale,
      env,
      updateProxy: prefs.proxy,
      fetchImpl,
    });
    if (manifestRelease) {
      return manifestRelease;
    }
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
    env,
    updateProxy: prefs.proxy,
    locale,
  });

  if (!response.ok) {
    // Seamless fallback to static `latest.json` when GitHub Releases API hits rate limits (403/429) or 5xx
    if (
      !triedManifest &&
      (response.status === 403 || response.status === 429 || response.status >= 500) &&
      (isGitHubApiHost(apiBase) || Boolean(explicitManifestUrl))
    ) {
      const fallbackRelease = await tryFetchReleaseManifest({
        manifestUrl: manifestUrlToTry,
        repo,
        requestedTag,
        downloadBase,
        timeoutMs,
        currentVersion,
        locale,
        env,
        updateProxy: prefs.proxy,
        fetchImpl,
      });
      if (fallbackRelease) {
        return fallbackRelease;
      }
    }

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
  options: {
    fetchImpl?: typeof fetch;
    idleTimeoutMs?: number;
    connectTimeoutMs?: number;
    expectedSize?: number;
    currentVersion: string;
    env?: Record<string, string | undefined>;
    updateProxy?: string;
    mirrorUrl?: string;
    locale: UpdateLocale;
    onProgress?: (receivedBytes: number, totalBytes: number | null) => void;
    onResetProgress?: () => void;
    onResolvedSource?: (source: "mirror" | "direct") => void;
  },
): Promise<Uint8Array> {
  validateReleaseUrl(url, "asset download");

  const bytes = await downloadBytesResilient(url, {
    label: "asset download",
    headers: {
      "User-Agent": `huma-cli/${options.currentVersion}`,
    },
    idleTimeoutMs: options.idleTimeoutMs ?? DEFAULT_DOWNLOAD_IDLE_STALL_MS,
    connectTimeoutMs: options.connectTimeoutMs,
    expectedSize: options.expectedSize,
    fetchImpl: options.fetchImpl,
    env: options.env,
    updateProxy: options.updateProxy,
    mirrorUrl: options.mirrorUrl,
    validateUrl: validateReleaseUrl,
    networkErrorHint: translateUpdate("networkErrorHint", options.locale),
    onProgress: options.onProgress,
    onResetProgress: options.onResetProgress,
    onResolvedSource: options.onResolvedSource,
  });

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
        locale,
        humaHome,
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
  readonly restartError?: string;
}

export interface PerformSelfUpdateOptions {
  readonly checkOnly?: boolean;
  readonly version?: string;
  readonly force?: boolean;
  readonly dryRun?: boolean;
  readonly json?: boolean;
  readonly humaHome?: string;
  readonly currentVersion?: string;
  readonly locale?: string | null;
  readonly repo?: string;
  readonly apiBase?: string;
  readonly downloadBase?: string;
  readonly manifestUrl?: string;
  readonly mirror?: string;
  readonly proxy?: string;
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
  readonly downloadIdleTimeoutMs?: number;
  readonly onProgress?: (snapshot: DownloadProgressSnapshot) => void;
  readonly writeProgress?: (chunk: string) => void;
  readonly isProgressTTY?: boolean;
}

/**
 * Restarts any currently running `huma daemon` background process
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

  if (!daemonStatus.running) {
    return { restartedDaemon: false };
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
  const errors: string[] = [];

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

  return {
    restartedDaemon,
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
  const fetchImpl = options?.fetchImpl;
  const prefs = resolveEffectiveUpdatePreferences({
    humaHome,
    mirror: options?.mirror,
    proxy: options?.proxy,
    env,
  });

  const release = await fetchReleaseInfo({
    repo: options?.repo,
    apiBase: options?.apiBase,
    downloadBase: options?.downloadBase,
    manifestUrl: options?.manifestUrl,
    version: options?.version,
    timeoutMs: options?.timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS,
    currentVersion,
    locale,
    humaHome,
    mirror: prefs.mirror,
    proxy: prefs.proxy,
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
  const aggregatedNotes =
    updateAvailable && release.recentReleases && release.recentReleases.length > 0
      ? aggregateReleaseNotesBetween(release.recentReleases, currentVersion, release.version, locale)
      : null;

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
    ...(aggregatedNotes && aggregatedNotes.stackedCount > 0
      ? {
          stackedCount: aggregatedNotes.stackedCount,
          ...(aggregatedNotes.firstNewVersion ? { firstNewVersion: aggregatedNotes.firstNewVersion } : {}),
          ...(aggregatedNotes.versionSpan ? { versionSpan: aggregatedNotes.versionSpan } : {}),
          ...(aggregatedNotes.stackedCount > 1 && aggregatedNotes.sections.length > 0
            ? { aggregatedSections: aggregatedNotes.sections }
            : {}),
        }
      : {}),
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
      : { restartedDaemon: false };

    return {
      ...baseResult,
      status: "updated",
      updated: true,
      command,
      ...(restartInfo.restartedDaemon ? { restartedDaemon: true } : {}),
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

  const checksumsCandidates: ReleaseAsset[] = [];
  const seenChecksums = new Set<string>();
  const preferredChecksumsNames = [
    ...(release.checksumsFile ? [release.checksumsFile] : []),
    "SHA256SUMS",
    "checksums.txt",
  ];
  for (const name of preferredChecksumsNames) {
    if (seenChecksums.has(name)) {
      continue;
    }
    const found = release.assets.find((a) => a.name === name);
    if (found) {
      seenChecksums.add(name);
      checksumsCandidates.push(found);
    }
  }
  if (checksumsCandidates.length === 0) {
    throw new Error(
      `Release ${release.tagName} does not contain SHA256SUMS or checksums.txt; refusing unverified binary update.`,
    );
  }

  // Validate target path (must be writable regular file, not a directory) before downloading
  const writableTarget = resolveWritableBinaryTarget(installInfo.executablePath);

  const isJsonMode = Boolean(options?.json) || process.argv.includes("--json");
  const isProgressTTY = options?.isProgressTTY ?? Boolean(process.stderr.isTTY && process.stdout.isTTY);
  const writeProgress =
    options?.writeProgress ??
    ((chunk: string) => {
      process.stderr.write(chunk);
    });
  const progressReporter = createDownloadProgressReporter({
    isTTY: isProgressTTY,
    silent: isJsonMode,
    write: writeProgress,
    onProgress: options?.onProgress,
  });

  const downloadIdleTimeoutMs = options?.downloadIdleTimeoutMs ?? DEFAULT_DOWNLOAD_IDLE_STALL_MS;
  let binaryBytes: Uint8Array;
  const downloadSourceState: { source: "mirror" | "direct" } = { source: "direct" };
  let actualSha256: string;
  try {
    binaryBytes = await downloadBytes(binaryAsset.browserDownloadUrl, {
      fetchImpl,
      idleTimeoutMs: downloadIdleTimeoutMs,
      connectTimeoutMs: options?.timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS,
      expectedSize: binaryAsset.size > 0 ? binaryAsset.size : undefined,
      currentVersion,
      env,
      updateProxy: prefs.proxy,
      mirrorUrl: prefs.mirror,
      locale,
      onProgress: (received, total) => progressReporter.update(received, total),
      onResetProgress: () => progressReporter.reset(),
      onResolvedSource: (source) => {
        downloadSourceState.source = source;
      },
    });

    // Security invariant: NEVER fetch checksums manifests (SHA256SUMS / checksums.txt)
    // through a third-party mirror — always fetch directly from canonical GitHub (or explicit test downloadBase).
    let usedChecksumsAsset: ReleaseAsset | null = null;
    let expectedSha256: string | null = null;
    let lastChecksumsError: unknown = null;
    for (const candidate of checksumsCandidates) {
      try {
        const checksumsBytes = await downloadBytes(candidate.browserDownloadUrl, {
          fetchImpl,
          idleTimeoutMs: options?.timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS,
          connectTimeoutMs: options?.timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS,
          currentVersion,
          env,
          updateProxy: prefs.proxy,
          locale,
        });
        const checksumsText = new TextDecoder("utf-8").decode(checksumsBytes);
        const checksumsMap = parseChecksumsFile(checksumsText);
        const foundSha = checksumsMap.get(assetName);
        usedChecksumsAsset = candidate;
        if (foundSha) {
          expectedSha256 = foundSha;
          break;
        }
        lastChecksumsError = new Error(
          `SHA-256 checksum entry for "${assetName}" was not found in ${candidate.name}.`,
        );
      } catch (err) {
        lastChecksumsError = err;
      }
    }
    if (!expectedSha256 || !usedChecksumsAsset) {
      throw lastChecksumsError instanceof Error
        ? lastChecksumsError
        : new Error(`Failed to download checksums file for ${release.tagName}.`);
    }

    if (binaryAsset.sha256 && binaryAsset.sha256 !== expectedSha256) {
      throw new Error(
        `SHA-256 checksum mismatch for ${assetName}: manifest expected ${binaryAsset.sha256}, ${usedChecksumsAsset.name} expected ${expectedSha256}. Aborting update.`,
      );
    }

    actualSha256 = computeSha256(binaryBytes);

    // If a third-party mirror returned corrupt/HTML/stale bytes, retry once directly from canonical GitHub.
    if (expectedSha256 !== actualSha256 && downloadSourceState.source === "mirror") {
      progressReporter.reset();
      binaryBytes = await downloadBytes(binaryAsset.browserDownloadUrl, {
        fetchImpl,
        idleTimeoutMs: downloadIdleTimeoutMs,
        connectTimeoutMs: options?.timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS,
        expectedSize: binaryAsset.size > 0 ? binaryAsset.size : undefined,
        currentVersion,
        env,
        updateProxy: prefs.proxy,
        locale,
        onProgress: (received, total) => progressReporter.update(received, total),
        onResetProgress: () => progressReporter.reset(),
        onResolvedSource: (source) => {
          downloadSourceState.source = source;
        },
      });
      actualSha256 = computeSha256(binaryBytes);
    }

    if (expectedSha256 !== actualSha256) {
      throw new Error(
        `SHA-256 checksum mismatch for ${assetName}: expected ${expectedSha256}, got ${actualSha256}. Aborting update.`,
      );
    }
    if (binaryAsset.sha256 && binaryAsset.sha256 !== actualSha256) {
      throw new Error(
        `SHA-256 checksum mismatch for ${assetName}: expected ${binaryAsset.sha256}, got ${actualSha256}. Aborting update.`,
      );
    }

    progressReporter.finish(
      true,
      binaryBytes.byteLength,
      binaryAsset.size > 0 ? binaryAsset.size : binaryBytes.byteLength,
    );
  } catch (err) {
    progressReporter.finish(false);
    throw err;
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
    : { restartedDaemon: false };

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

  if (result.restartedDaemon) {
    lines.push(`  ${pc.green(`Restarted running daemon with v${latest}.`)}`);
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
  if (
    result.stackedCount !== undefined &&
    result.stackedCount > 1 &&
    result.versionSpan &&
    result.aggregatedSections &&
    result.aggregatedSections.length > 0
  ) {
    lines.push(
      pc.bold(
        formatMultiVersionWhatsNewHeader({
          currentVersion: result.currentVersion,
          targetVersion: result.targetVersion,
          stackedCount: result.stackedCount,
          versionSpan: result.versionSpan,
          locale,
        }),
      ),
    );
    lines.push(
      formatAggregatedReleaseNotesForTerminal(result.aggregatedSections, { locale, indent: "  " }),
    );
  } else {
    lines.push(pc.bold(translateUpdate("whatsNewHeader", locale, { tag: result.tagName })));
    lines.push(formatReleaseNotesForTerminal(result.releaseNotes, { locale, indent: "  " }));
  }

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
