import { createHash } from "node:crypto";
import { existsSync, lstatSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import {
  buildFallbackReleaseNotes,
  extractReleaseNotes,
  normalizeReleaseTag,
} from "./extract-release-notes.ts";
import { compareSemverTags, parseSemverTag } from "./select-latest-tag.ts";
export {
  compareSemverTags,
  evaluateLatestTag,
  extractPublishedStableTags,
  isHighestSemverTag,
  isPrereleaseSemverTag,
  normalizeTag,
  parseGhReleaseListJson,
  parseSemverTag,
  type GitHubReleaseSummary,
  type LatestTagDecision,
  type ParsedSemverTag,
} from "./select-latest-tag.ts";

const ROOT = resolve(import.meta.dir, "..");
const DEFAULT_CHANGELOG_PATH = join(ROOT, "CHANGELOG.md");

export const RELEASE_MANIFEST_SCHEMA_VERSION = 1 as const;
export const DEFAULT_HUMA_REPO = "langchou/huma";
export const UNIFIED_CHECKSUMS_FILENAME = "SHA256SUMS";
export const RELEASE_MANIFEST_FILENAME = "latest.json";
export const DEFAULT_RECENT_RELEASES_LIMIT = 25;

export const DEFAULT_EXCLUDED_ASSET_NAMES: ReadonlySet<string> = new Set([
  RELEASE_MANIFEST_FILENAME,
  UNIFIED_CHECKSUMS_FILENAME,
  `${UNIFIED_CHECKSUMS_FILENAME}.sig`,
  "checksums.txt",
  "checksums-macos-app.txt",
  "release-notes.md",
]);

const REPO_SLUG_REGEX = /^[A-Za-z0-9._-]+\/[A-Za-z0-9._-]+$/;

export type ManifestLocale = "en" | "zh-CN";

export interface ReleaseArtifactDigest {
  readonly name: string;
  readonly size: number;
  readonly sha256: string;
}

export interface ReleaseManifestAsset {
  readonly url: string;
  readonly size: number;
  readonly sha256: string;
}

export interface ReleaseNotesByLocale {
  readonly en: string;
  readonly "zh-CN": string;
}

export interface RecentReleaseEntry {
  readonly version: string;
  readonly tag: string;
  readonly date?: string;
  readonly notesByLocale: ReleaseNotesByLocale;
}

export interface ReleaseManifest {
  readonly schemaVersion: typeof RELEASE_MANIFEST_SCHEMA_VERSION;
  readonly version: string;
  readonly tag: string;
  readonly name: string;
  readonly publishedAt: string;
  readonly releaseUrl: string;
  readonly notes: string;
  readonly notesByLocale: ReleaseNotesByLocale;
  readonly checksumsFile: string;
  readonly assets: Record<string, ReleaseManifestAsset>;
  readonly recentReleases: readonly RecentReleaseEntry[];
}

export interface BuildReleaseManifestInput {
  readonly tag: string;
  readonly repo?: string;
  readonly name?: string;
  readonly publishedAt?: string;
  readonly releaseUrl?: string;
  readonly downloadBaseUrl?: string;
  readonly notes: string;
  readonly checksumsFile?: string;
  readonly artifacts: readonly ReleaseArtifactDigest[];
  readonly recentReleases?: readonly RecentReleaseEntry[];
}

export interface GenerateReleaseManifestFilesOptions {
  readonly distDir: string;
  readonly tag: string;
  readonly repo?: string;
  readonly name?: string;
  readonly publishedAt?: string;
  readonly releaseUrl?: string;
  readonly downloadBaseUrl?: string;
  readonly notes?: string;
  readonly notesFile?: string;
  readonly changelogPath?: string;
  readonly recentReleases?: readonly RecentReleaseEntry[];
  readonly maxRecentReleases?: number;
  readonly strictNotes?: boolean;
  readonly exclude?: ReadonlySet<string>;
  readonly requireFiles?: readonly string[];
  readonly verifyLegacyChecksums?: boolean;
}

export interface GenerateReleaseManifestFilesResult {
  readonly manifest: ReleaseManifest;
  readonly checksumsContent: string;
  readonly manifestPath: string;
  readonly checksumsPath: string;
  readonly artifacts: readonly ReleaseArtifactDigest[];
}

function compareAscii(a: string, b: string): number {
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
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

export function normalizeCanonicalTag(rawTag: string): { tag: string; version: string } {
  const cleaned = normalizeReleaseTag(rawTag);
  if (!cleaned) {
    throw new Error("Release tag cannot be empty.");
  }
  if (/[\s/\\]/.test(cleaned) || cleaned === "." || cleaned === "..") {
    throw new Error(`Invalid release tag "${rawTag}".`);
  }
  const version = cleaned.replace(/^[vV]/, "");
  if (!version) {
    throw new Error(`Invalid release tag "${rawTag}": missing version component.`);
  }
  const tag = /^[vV]/.test(cleaned) ? `v${version}` : `v${cleaned}`;
  return { tag, version };
}

// ---------------------------------------------------------------------------
// Bilingual release notes splitting (mirrors packages/cli/src/i18n.ts)
// ---------------------------------------------------------------------------

const LANG_COMMENT_BLOCK_RE =
  /<!--\s*lang\s*:\s*([a-zA-Z0-9_-]+)\s*-->([\s\S]*?)<!--\s*\/\s*lang(?:\s*:\s*\1)?\s*-->/gi;

const MAGPIE_ZH_DIVIDER_RE = /^<!--\s*lang\s*:\s*(zh(?:[-_]cn)?)\s*-->$/im;

const EN_HEADING_RE =
  /^(?:what['’]?s\s+(?:new|changed)(?:\s+in\s+v?[\w.-]+)?(?:\s*\(en(?:glish)?\))?|english(?:\s+(?:release\s+notes|changelog|notes))?(?:\s*\(en\))?|release\s+notes(?:\s*\(en(?:glish)?\))?|changelog(?:\s*\(en(?:glish)?\))?)$/i;

const ZH_HEADING_RE =
  /^(?:(?:中文更新说明|更新说明|更新日志|更新内容|新版特性|版本说明|简体中文|中文(?:版|说明|更新日志)?)(?:\s*\(zh(?:-cn)?\))?|(?:what['’]?s\s+new|release\s+notes|changelog)\s*\(zh(?:-cn)?\))$/i;

function normalizeLocaleTag(raw: string | undefined): ManifestLocale | null {
  if (!raw) return null;
  const cleaned = raw.trim().toLowerCase().replace(/_/g, "-");
  if (cleaned === "en" || cleaned.startsWith("en-")) {
    return "en";
  }
  if (cleaned === "zh" || cleaned.startsWith("zh-")) {
    return "zh-CN";
  }
  return null;
}

function classifyBilingualHeading(headingText: string): ManifestLocale | null {
  const cleaned = headingText
    .replace(/[`*_~]/g, "")
    .replace(/[:：]+$/, "")
    .trim();
  if (cleaned.length === 0) {
    return null;
  }
  if (ZH_HEADING_RE.test(cleaned)) {
    return "zh-CN";
  }
  if (EN_HEADING_RE.test(cleaned)) {
    return "en";
  }
  return null;
}

function trimMarkdownDividers(text: string): string {
  const lines = text.split("\n");
  let start = 0;
  let end = lines.length;

  const isBlankOrRule = (line: string): boolean => {
    const trimmed = line.trim();
    return trimmed.length === 0 || /^(-{3,}|\*{3,}|_{3,})$/.test(trimmed);
  };

  while (start < end && isBlankOrRule(lines[start]!)) {
    start += 1;
  }
  while (end > start && isBlankOrRule(lines[end - 1]!)) {
    end -= 1;
  }
  return lines.slice(start, end).join("\n").trim();
}

export function extractNotesByLocale(rawNotes: string): ReleaseNotesByLocale {
  const normalized = rawNotes.replace(/\r\n/g, "\n").trim();
  if (normalized.length === 0) {
    return { en: "", "zh-CN": "" };
  }

  // Strategy 1: Paired HTML comment blocks (`<!-- lang:en --> ... <!-- /lang:en -->`)
  const blocksByLocale: Record<ManifestLocale, string[]> = { en: [], "zh-CN": [] };
  let matchedAnyCommentBlock = false;
  LANG_COMMENT_BLOCK_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = LANG_COMMENT_BLOCK_RE.exec(normalized)) !== null) {
    const tagLocale = normalizeLocaleTag(match[1]);
    const inner = trimMarkdownDividers(match[2] ?? "");
    if (tagLocale) {
      matchedAnyCommentBlock = true;
      if (inner.length > 0) {
        blocksByLocale[tagLocale].push(inner);
      }
    }
  }

  if (matchedAnyCommentBlock) {
    const enText = blocksByLocale.en.join("\n\n");
    const zhText = blocksByLocale["zh-CN"].join("\n\n");
    return {
      en: enText || zhText,
      "zh-CN": zhText || enText,
    };
  }

  // Strategy 1b: Single unclosed `<!-- lang:zh -->` divider (Magpie convention)
  const dividerMatch = MAGPIE_ZH_DIVIDER_RE.exec(normalized);
  if (dividerMatch && dividerMatch.index !== undefined) {
    const before = trimMarkdownDividers(normalized.slice(0, dividerMatch.index));
    const after = trimMarkdownDividers(
      normalized.slice(dividerMatch.index + dividerMatch[0].length),
    );
    if (before.length > 0 || after.length > 0) {
      return {
        en: before || after,
        "zh-CN": after || before,
      };
    }
  }

  // Strategy 2: Bilingual headings when BOTH English and Chinese section headings exist
  const lines = normalized.split("\n");
  const markers: Array<{ lineIndex: number; locale: ManifestLocale }> = [];
  let inCodeFence = false;

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i]!;
    if (/^\s*```/.test(line)) {
      inCodeFence = !inCodeFence;
      continue;
    }
    if (inCodeFence) {
      continue;
    }
    const headingMatch = /^(#{1,3})\s+(.+?)\s*$/.exec(line);
    if (!headingMatch) {
      continue;
    }
    const headingLocale = classifyBilingualHeading(headingMatch[2]!);
    if (headingLocale) {
      markers.push({ lineIndex: i, locale: headingLocale });
    }
  }

  const hasEn = markers.some((m) => m.locale === "en");
  const hasZh = markers.some((m) => m.locale === "zh-CN");

  if (hasEn && hasZh) {
    const byLocale: Record<ManifestLocale, string[]> = { en: [], "zh-CN": [] };
    for (let i = 0; i < markers.length; i += 1) {
      const current = markers[i]!;
      const next = markers[i + 1];
      const endLine = next ? next.lineIndex : lines.length;
      const slice = lines.slice(current.lineIndex + 1, endLine).join("\n");
      const cleaned = trimMarkdownDividers(slice);
      if (cleaned.length > 0) {
        byLocale[current.locale].push(cleaned);
      }
    }
    const enText = byLocale.en.join("\n\n");
    const zhText = byLocale["zh-CN"].join("\n\n");
    if (enText.length > 0 || zhText.length > 0) {
      return {
        en: enText || zhText,
        "zh-CN": zhText || enText,
      };
    }
  }

  // Strategy 3: Monolingual release notes
  return {
    en: normalized,
    "zh-CN": normalized,
  };
}

// ---------------------------------------------------------------------------
// Multi-version changelog parser for embedded `recentReleases`
// ---------------------------------------------------------------------------

function cleanChangelogSectionBody(collected: string[]): string {
  const lines = [...collected];
  while (lines.length > 0) {
    const last = lines[lines.length - 1]!.trim();
    if (last === "" || last === "---" || /^\[[^\]]+\]:\s+\S+/.test(last)) {
      lines.pop();
    } else {
      break;
    }
  }
  while (lines.length > 0 && lines[0]!.trim() === "") {
    lines.shift();
  }
  return lines.join("\n").trim();
}

/**
 * Pure parser that extracts up to `maxCount` recent SemVer releases (<= `upToTag`
 * when specified), sorted newest-first, with localized `{ en, "zh-CN" }` notes
 * and optional release date (`YYYY-MM-DD`) parsed from `CHANGELOG.md`.
 */
export function parseRecentReleasesFromChangelog(
  markdown: string,
  maxCount: number = DEFAULT_RECENT_RELEASES_LIMIT,
  upToTag?: string,
): RecentReleaseEntry[] {
  if (maxCount <= 0 || !markdown || markdown.trim().length === 0) {
    return [];
  }

  const upToParsed = upToTag && upToTag.trim().length > 0 ? parseSemverTag(upToTag) : null;
  const lines = markdown.replace(/\r\n/g, "\n").split("\n");

  let inCodeFence = false;
  let fenceChar = "";
  let activeHeader: { version: string; tag: string; date?: string } | null = null;
  let activeLines: string[] = [];

  const entriesByVersion = new Map<string, RecentReleaseEntry>();

  const flushActive = (): void => {
    if (!activeHeader) {
      return;
    }
    const body = cleanChangelogSectionBody(activeLines);
    const notesByLocale = extractNotesByLocale(body);
    if (!entriesByVersion.has(activeHeader.version)) {
      entriesByVersion.set(activeHeader.version, {
        version: activeHeader.version,
        tag: activeHeader.tag,
        ...(activeHeader.date ? { date: activeHeader.date } : {}),
        notesByLocale,
      });
    }
    activeHeader = null;
    activeLines = [];
  };

  for (const line of lines) {
    const trimmed = line.trim();
    const fenceMatch = /^(`{3,}|~{3,})/.exec(trimmed);
    if (fenceMatch) {
      const markerChar = fenceMatch[1]![0]!;
      if (!inCodeFence) {
        inCodeFence = true;
        fenceChar = markerChar;
      } else if (markerChar === fenceChar) {
        inCodeFence = false;
        fenceChar = "";
      }
      if (activeHeader) {
        activeLines.push(line);
      }
      continue;
    }

    if (!inCodeFence) {
      const headingMatch = /^##\s+(.+)$/.exec(line);
      if (headingMatch) {
        flushActive();
        const headingText = headingMatch[1]!.trim();
        const tokenMatch = /^\[?([^\]\s]+)\]?(?:\s+(.*))?$/.exec(headingText);
        const headingToken = tokenMatch?.[1];
        const remainder = tokenMatch?.[2] ?? "";
        const parsedSemver = headingToken ? parseSemverTag(headingToken) : null;
        if (parsedSemver) {
          const canonicalTag = `v${parsedSemver.normalized}`;
          if (!upToParsed || compareSemverTags(canonicalTag, upToParsed.raw) <= 0) {
            const dateMatch = /\b(\d{4}-\d{2}-\d{2})\b/.exec(remainder);
            activeHeader = {
              version: parsedSemver.normalized,
              tag: canonicalTag,
              ...(dateMatch ? { date: dateMatch[1]! } : {}),
            };
            activeLines = [];
          }
        }
        continue;
      }
    }

    if (activeHeader) {
      activeLines.push(line);
    }
  }

  flushActive();

  const sorted = [...entriesByVersion.values()].sort((a, b) => compareSemverTags(b.tag, a.tag));
  return sorted.slice(0, maxCount);
}

// ---------------------------------------------------------------------------
// Checksum & artifact discovery helpers
// ---------------------------------------------------------------------------

export function computeFileSha256(filePath: string): { size: number; sha256: string } {
  const bytes = readFileSync(filePath);
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  return { size: bytes.byteLength, sha256 };
}

export function formatSha256Sums(artifacts: readonly ReleaseArtifactDigest[]): string {
  const sorted = [...artifacts].sort((a, b) => compareAscii(a.name, b.name));
  if (sorted.length === 0) {
    return "";
  }
  return `${sorted.map((item) => `${item.sha256.toLowerCase()}  ${item.name}`).join("\n")}\n`;
}

export function parseSha256Sums(content: string): Map<string, string> {
  const map = new Map<string, string>();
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
      map.set(basename(rawName), digest);
    }
  }
  return map;
}

export function collectReleaseArtifacts(
  distDir: string,
  options?: { exclude?: ReadonlySet<string> },
): ReleaseArtifactDigest[] {
  const resolvedDist = resolve(distDir);
  if (!existsSync(resolvedDist)) {
    throw new Error(`Release artifact directory does not exist: ${resolvedDist}`);
  }
  const distStat = lstatSync(resolvedDist);
  if (!distStat.isDirectory()) {
    throw new Error(`Release artifact path is not a directory: ${resolvedDist}`);
  }

  const excluded = options?.exclude ?? DEFAULT_EXCLUDED_ASSET_NAMES;
  const entries = readdirSync(resolvedDist).sort(compareAscii);
  const artifacts: ReleaseArtifactDigest[] = [];

  for (const name of entries) {
    if (name.startsWith(".") || excluded.has(name)) {
      continue;
    }
    const fullPath = join(resolvedDist, name);
    const stat = lstatSync(fullPath);
    if (!stat.isFile()) {
      continue;
    }
    const { size, sha256 } = computeFileSha256(fullPath);
    artifacts.push({ name, size, sha256 });
  }

  return artifacts;
}

export function verifyLegacyChecksums(
  distDir: string,
  artifacts: readonly ReleaseArtifactDigest[],
  legacyFiles: readonly string[] = ["checksums.txt", "checksums-macos-app.txt"],
): void {
  const resolvedDist = resolve(distDir);
  const actualByName = new Map(artifacts.map((item) => [item.name, item.sha256.toLowerCase()]));

  for (const filename of legacyFiles) {
    const legacyPath = join(resolvedDist, filename);
    if (!existsSync(legacyPath)) {
      continue;
    }
    const parsed = parseSha256Sums(readFileSync(legacyPath, "utf-8"));
    if (parsed.size === 0) {
      throw new Error(`Legacy checksum file "${filename}" contains no valid SHA-256 entries.`);
    }
    for (const [assetName, expectedHash] of parsed.entries()) {
      const actualHash = actualByName.get(assetName);
      if (!actualHash) {
        throw new Error(
          `Legacy checksum file "${filename}" references missing release artifact "${assetName}".`,
        );
      }
      if (actualHash !== expectedHash) {
        throw new Error(
          `SHA-256 mismatch between "${filename}" and "${assetName}": expected ${expectedHash}, got ${actualHash}.`,
        );
      }
    }
  }
}

export function buildReleaseManifest(input: BuildReleaseManifestInput): ReleaseManifest {
  const { tag, version } = normalizeCanonicalTag(input.tag);
  const repo = validateRepoSlug(input.repo ?? DEFAULT_HUMA_REPO);
  const name = input.name?.trim() || `Huma ${tag}`;
  const publishedAt = input.publishedAt?.trim() || new Date().toISOString();
  const releaseUrl =
    input.releaseUrl?.trim() ||
    `https://github.com/${repo}/releases/tag/${encodeURIComponent(tag)}`;
  const downloadBaseUrl = (
    input.downloadBaseUrl?.trim() ||
    `https://github.com/${repo}/releases/download/${encodeURIComponent(tag)}`
  ).replace(/\/+$/, "");
  const checksumsFile = input.checksumsFile?.trim() || UNIFIED_CHECKSUMS_FILENAME;

  const notes = input.notes.replace(/\r\n/g, "\n").trim();
  const notesByLocale = extractNotesByLocale(notes);

  const sortedArtifacts = [...input.artifacts].sort((a, b) => compareAscii(a.name, b.name));
  const assets: Record<string, ReleaseManifestAsset> = {};
  for (const artifact of sortedArtifacts) {
    assets[artifact.name] = {
      url: `${downloadBaseUrl}/${encodeURIComponent(artifact.name)}`,
      size: artifact.size,
      sha256: artifact.sha256.toLowerCase(),
    };
  }

  const recentReleases = input.recentReleases ? [...input.recentReleases] : [];

  return {
    schemaVersion: RELEASE_MANIFEST_SCHEMA_VERSION,
    version,
    tag,
    name,
    publishedAt,
    releaseUrl,
    notes,
    notesByLocale,
    checksumsFile,
    assets,
    recentReleases,
  };
}

function resolveReleaseNotesText(options: GenerateReleaseManifestFilesOptions, tag: string): string {
  if (options.notes !== undefined) {
    return options.notes;
  }
  if (options.notesFile) {
    const resolvedNotesPath = resolve(options.notesFile);
    if (!existsSync(resolvedNotesPath)) {
      throw new Error(`Release notes file not found: ${resolvedNotesPath}`);
    }
    return readFileSync(resolvedNotesPath, "utf-8");
  }

  const changelogPath = options.changelogPath
    ? resolve(options.changelogPath)
    : DEFAULT_CHANGELOG_PATH;
  if (existsSync(changelogPath)) {
    const extracted = extractReleaseNotes(readFileSync(changelogPath, "utf-8"), tag);
    if (extracted) {
      return extracted;
    }
  }

  if (options.strictNotes) {
    throw new Error(`No release notes section found for ${tag} in ${changelogPath}`);
  }
  return buildFallbackReleaseNotes(tag);
}

function extractIsoDate(iso?: string): string | undefined {
  if (!iso) return undefined;
  const candidate = iso.trim().slice(0, 10);
  return /^\d{4}-\d{2}-\d{2}$/.test(candidate) ? candidate : undefined;
}

function resolveRecentReleases(
  options: GenerateReleaseManifestFilesOptions,
  tag: string,
  version: string,
  notes: string,
  publishedAt?: string,
): RecentReleaseEntry[] {
  const maxCount = options.maxRecentReleases ?? DEFAULT_RECENT_RELEASES_LIMIT;
  if (maxCount <= 0) {
    return [];
  }
  if (options.recentReleases !== undefined) {
    return options.recentReleases.slice(0, maxCount);
  }

  let fromChangelog: RecentReleaseEntry[] = [];
  if (options.changelogPath) {
    const resolvedChangelog = resolve(options.changelogPath);
    if (!existsSync(resolvedChangelog)) {
      throw new Error(`Changelog file not found: ${resolvedChangelog}`);
    }
    fromChangelog = parseRecentReleasesFromChangelog(
      readFileSync(resolvedChangelog, "utf-8"),
      maxCount,
      tag,
    );
  } else if (existsSync(DEFAULT_CHANGELOG_PATH)) {
    fromChangelog = parseRecentReleasesFromChangelog(
      readFileSync(DEFAULT_CHANGELOG_PATH, "utf-8"),
      maxCount,
      tag,
    );
  }

  const hasExplicitNotes = options.notes !== undefined || options.notesFile !== undefined;
  const notesByLocale = extractNotesByLocale(notes);
  const existingIdx = fromChangelog.findIndex((entry) => entry.version === version);

  if (existingIdx >= 0) {
    if (hasExplicitNotes && (notesByLocale.en.length > 0 || notesByLocale["zh-CN"].length > 0)) {
      const existing = fromChangelog[existingIdx]!;
      const updated = [...fromChangelog];
      updated[existingIdx] = {
        ...existing,
        notesByLocale,
      };
      return updated;
    }
    return fromChangelog;
  }

  if (notesByLocale.en.length > 0 || notesByLocale["zh-CN"].length > 0) {
    const date = extractIsoDate(publishedAt);
    const currentEntry: RecentReleaseEntry = {
      version,
      tag,
      ...(date ? { date } : {}),
      notesByLocale,
    };
    return [currentEntry, ...fromChangelog].slice(0, maxCount);
  }

  return fromChangelog;
}

export function generateReleaseManifestFiles(
  options: GenerateReleaseManifestFilesOptions,
): GenerateReleaseManifestFilesResult {
  const resolvedDist = resolve(options.distDir);
  const { tag, version } = normalizeCanonicalTag(options.tag);
  const artifacts = collectReleaseArtifacts(resolvedDist, { exclude: options.exclude });

  if (artifacts.length === 0) {
    throw new Error(`No downloadable release artifacts found in ${resolvedDist}.`);
  }

  if (options.verifyLegacyChecksums) {
    verifyLegacyChecksums(resolvedDist, artifacts);
  }

  const notes = resolveReleaseNotesText(options, tag);
  const publishedAt = options.publishedAt?.trim() || new Date().toISOString();
  const recentReleases = resolveRecentReleases(options, tag, version, notes, publishedAt);
  const manifest = buildReleaseManifest({
    tag,
    repo: options.repo,
    name: options.name,
    publishedAt,
    releaseUrl: options.releaseUrl,
    downloadBaseUrl: options.downloadBaseUrl,
    notes,
    checksumsFile: UNIFIED_CHECKSUMS_FILENAME,
    artifacts,
    recentReleases,
  });

  const checksumsContent = formatSha256Sums(artifacts);
  const checksumsPath = join(resolvedDist, UNIFIED_CHECKSUMS_FILENAME);
  const manifestPath = join(resolvedDist, RELEASE_MANIFEST_FILENAME);

  writeFileSync(checksumsPath, checksumsContent, "utf-8");
  writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`, "utf-8");

  if (options.requireFiles && options.requireFiles.length > 0) {
    const missing = options.requireFiles.filter((file) => {
      const candidate = join(resolvedDist, file);
      return !existsSync(candidate) || !lstatSync(candidate).isFile();
    });
    if (missing.length > 0) {
      throw new Error(
        `Missing required release files in ${resolvedDist}: ${missing.join(", ")}`,
      );
    }
  }

  return {
    manifest,
    checksumsContent,
    manifestPath,
    checksumsPath,
    artifacts,
  };
}

// ---------------------------------------------------------------------------
// CLI entrypoint
// ---------------------------------------------------------------------------

interface CliArgs {
  distDir?: string;
  tag?: string;
  repo: string;
  name?: string;
  publishedAt?: string;
  notesFile?: string;
  changelogPath?: string;
  maxRecentReleases?: number;
  strictNotes: boolean;
  verifyLegacyChecksums: boolean;
  requireFiles: string[];
}

function parseCliArgs(argv: readonly string[]): CliArgs {
  let distDir: string | undefined;
  let tag: string | undefined;
  let repo = process.env.GITHUB_REPOSITORY?.trim() || DEFAULT_HUMA_REPO;
  let name: string | undefined;
  let publishedAt: string | undefined;
  let notesFile: string | undefined;
  let changelogPath: string | undefined;
  let maxRecentReleases: number | undefined;
  let strictNotes = false;
  let verifyLegacyChecksums = false;
  const requireFiles: string[] = [];

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]!;
    if (arg === "--strict-notes" || arg === "--strict") {
      strictNotes = true;
    } else if (arg === "--verify-legacy-checksums") {
      verifyLegacyChecksums = true;
    } else if (arg.startsWith("--dist-dir=") || arg.startsWith("--dist=")) {
      distDir = arg.slice(arg.indexOf("=") + 1);
    } else if ((arg === "--dist-dir" || arg === "--dist") && i + 1 < argv.length) {
      distDir = argv[++i];
    } else if (arg.startsWith("--tag=")) {
      tag = arg.slice("--tag=".length);
    } else if (arg === "--tag" && i + 1 < argv.length) {
      tag = argv[++i];
    } else if (arg.startsWith("--repo=")) {
      repo = arg.slice("--repo=".length);
    } else if (arg === "--repo" && i + 1 < argv.length) {
      repo = argv[++i]!;
    } else if (arg.startsWith("--name=")) {
      name = arg.slice("--name=".length);
    } else if (arg === "--name" && i + 1 < argv.length) {
      name = argv[++i];
    } else if (arg.startsWith("--published-at=")) {
      publishedAt = arg.slice("--published-at=".length);
    } else if (arg === "--published-at" && i + 1 < argv.length) {
      publishedAt = argv[++i];
    } else if (arg.startsWith("--notes-file=")) {
      notesFile = arg.slice("--notes-file=".length);
    } else if (arg === "--notes-file" && i + 1 < argv.length) {
      notesFile = argv[++i];
    } else if (arg.startsWith("--changelog=")) {
      changelogPath = arg.slice("--changelog=".length);
    } else if (arg === "--changelog" && i + 1 < argv.length) {
      changelogPath = argv[++i];
    } else if (arg.startsWith("--max-recent-releases=")) {
      const parsed = Number.parseInt(arg.slice("--max-recent-releases=".length), 10);
      if (!Number.isFinite(parsed) || parsed < 0) {
        throw new Error(`Invalid --max-recent-releases value: "${arg}".`);
      }
      maxRecentReleases = parsed;
    } else if (arg === "--max-recent-releases" && i + 1 < argv.length) {
      const rawVal = argv[++i]!;
      const parsed = Number.parseInt(rawVal, 10);
      if (!Number.isFinite(parsed) || parsed < 0) {
        throw new Error(`Invalid --max-recent-releases value: "${rawVal}".`);
      }
      maxRecentReleases = parsed;
    } else if (arg.startsWith("--require-files=")) {
      requireFiles.push(
        ...arg
          .slice("--require-files=".length)
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
      );
    } else if (arg === "--require-files" && i + 1 < argv.length) {
      requireFiles.push(
        ...argv[++i]!
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
      );
    }
  }

  if (!tag && process.env.GITHUB_REF_NAME) {
    tag = process.env.GITHUB_REF_NAME;
  }

  return {
    distDir,
    tag,
    repo,
    name,
    publishedAt,
    notesFile,
    changelogPath,
    maxRecentReleases,
    strictNotes,
    verifyLegacyChecksums,
    requireFiles,
  };
}

if (import.meta.main) {
  const args = parseCliArgs(process.argv.slice(2));
  if (!args.distDir || !args.tag) {
    console.error(
      "Usage: bun run scripts/generate-release-manifest.ts --dist-dir <dir> --tag <tag> [--repo <owner/repo>] [--notes-file <path>] [--changelog <path>] [--max-recent-releases <n>] [--strict-notes] [--verify-legacy-checksums] [--require-files <f1,f2>]",
    );
    process.exit(1);
  }

  const result = generateReleaseManifestFiles({
    distDir: resolve(process.cwd(), args.distDir),
    tag: args.tag,
    repo: args.repo,
    name: args.name,
    publishedAt: args.publishedAt,
    notesFile: args.notesFile ? resolve(process.cwd(), args.notesFile) : undefined,
    changelogPath: args.changelogPath ? resolve(process.cwd(), args.changelogPath) : undefined,
    maxRecentReleases: args.maxRecentReleases,
    strictNotes: args.strictNotes,
    verifyLegacyChecksums: args.verifyLegacyChecksums,
    requireFiles: args.requireFiles,
  });

  console.log(
    `Generated ${result.checksumsPath} and ${result.manifestPath} for ${result.manifest.tag} (${result.artifacts.length} assets, ${result.manifest.recentReleases.length} recent releases).`,
  );
}
