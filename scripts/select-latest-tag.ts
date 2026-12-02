import { appendFileSync, readFileSync } from "node:fs";

const SEMVER_REGEX =
  /^[vV]?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$/;

export interface ParsedSemverTag {
  readonly major: number;
  readonly minor: number;
  readonly patch: number;
  readonly prerelease: readonly (string | number)[];
  readonly build: readonly string[];
  readonly isPrerelease: boolean;
  readonly raw: string;
  readonly normalized: string;
}

export interface GitHubReleaseSummary {
  readonly tagName?: string;
  readonly tag_name?: string;
  readonly isDraft?: boolean;
  readonly draft?: boolean;
  readonly isPrerelease?: boolean;
  readonly prerelease?: boolean;
}

export interface LatestTagDecision {
  readonly tag: string;
  readonly version: string | null;
  readonly isValidSemver: boolean;
  readonly isPrerelease: boolean;
  readonly isHighest: boolean;
  readonly highestExistingTag: string | null;
}

export function normalizeTag(rawTag: string): string {
  return rawTag.trim().replace(/^refs\/tags\//i, "");
}

export function parseSemverTag(rawTag: string): ParsedSemverTag | null {
  const cleaned = normalizeTag(rawTag);
  const match = SEMVER_REGEX.exec(cleaned);
  if (!match) {
    return null;
  }

  const major = Number.parseInt(match[1]!, 10);
  const minor = Number.parseInt(match[2]!, 10);
  const patch = Number.parseInt(match[3]!, 10);
  const prereleaseRaw = match[4];
  const buildRaw = match[5];

  const prerelease: (string | number)[] = prereleaseRaw
    ? prereleaseRaw
        .split(".")
        .map((ident) => (/^\d+$/.test(ident) ? Number.parseInt(ident, 10) : ident))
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
    isPrerelease: prerelease.length > 0,
    raw: cleaned,
    normalized,
  };
}

export function isPrereleaseSemverTag(rawTag: string): boolean {
  const parsed = parseSemverTag(rawTag);
  return parsed !== null && parsed.isPrerelease;
}

/**
 * Strict SemVer 2.0.0 precedence comparison.
 * Returns -1 if a < b, 0 if a == b, 1 if a > b.
 * Build metadata (+...) is ignored per SemVer 2.0.0 section 10.
 */
export function compareSemverTags(a: string, b: string): -1 | 0 | 1 {
  const va = parseSemverTag(a);
  const vb = parseSemverTag(b);
  if (!va) {
    throw new Error(`Invalid SemVer 2.0.0 tag: "${a}"`);
  }
  if (!vb) {
    throw new Error(`Invalid SemVer 2.0.0 tag: "${b}"`);
  }

  if (va.major !== vb.major) return va.major < vb.major ? -1 : 1;
  if (va.minor !== vb.minor) return va.minor < vb.minor ? -1 : 1;
  if (va.patch !== vb.patch) return va.patch < vb.patch ? -1 : 1;

  if (!va.isPrerelease && !vb.isPrerelease) return 0;
  if (va.isPrerelease && !vb.isPrerelease) return -1;
  if (!va.isPrerelease && vb.isPrerelease) return 1;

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

/**
 * Extracts published, non-draft, non-prerelease release tags from GitHub CLI
 * (`gh release list --json tagName,isDraft,isPrerelease`) or REST API JSON.
 */
export function extractPublishedStableTags(releases: readonly GitHubReleaseSummary[]): string[] {
  const tags: string[] = [];
  for (const item of releases) {
    if (!item || typeof item !== "object") {
      continue;
    }
    const isDraft = Boolean(item.isDraft ?? item.draft);
    const isPrerelease = Boolean(item.isPrerelease ?? item.prerelease);
    if (isDraft || isPrerelease) {
      continue;
    }
    const rawTag = item.tagName ?? item.tag_name;
    if (typeof rawTag !== "string" || rawTag.trim().length === 0) {
      continue;
    }
    const normalized = normalizeTag(rawTag);
    const parsed = parseSemverTag(normalized);
    if (!parsed || parsed.isPrerelease) {
      continue;
    }
    tags.push(normalized);
  }
  return tags;
}

export function parseGhReleaseListJson(rawJson: string): string[] {
  const trimmed = rawJson.trim();
  if (!trimmed) {
    return [];
  }
  const parsed: unknown = JSON.parse(trimmed);
  if (!Array.isArray(parsed)) {
    throw new Error("Expected a JSON array of GitHub releases.");
  }
  return extractPublishedStableTags(parsed as GitHubReleaseSummary[]);
}

/**
 * Evaluates whether `targetTag` should be marked as the GitHub `Latest` release
 * given a list of existing published non-draft, non-prerelease tags.
 *
 * Rules:
 * - Invalid SemVer tags or prerelease tags (e.g. `v0.3.0-rc.1`) NEVER become `Latest`.
 * - Non-SemVer or prerelease entries in `existingTags` are safely ignored.
 * - If no existing stable SemVer tag is strictly higher than `targetTag`,
 *   returns `isHighest: true` (so both a brand-new highest release and a rerun
 *   of the current highest release remain `Latest`, while rerunning an older
 *   tag or losing a race to a concurrent newer tag returns `isHighest: false`).
 */
export function evaluateLatestTag(
  targetTag: string,
  existingTags: readonly string[],
): LatestTagDecision {
  const normalizedTarget = normalizeTag(targetTag);
  const parsedTarget = parseSemverTag(normalizedTarget);

  let highestExistingTag: string | null = null;
  for (const rawExisting of existingTags) {
    const normalizedExisting = normalizeTag(rawExisting);
    const parsedExisting = parseSemverTag(normalizedExisting);
    if (!parsedExisting || parsedExisting.isPrerelease) {
      continue;
    }
    if (
      highestExistingTag === null ||
      compareSemverTags(normalizedExisting, highestExistingTag) > 0
    ) {
      highestExistingTag = normalizedExisting;
    }
  }

  if (!parsedTarget) {
    return {
      tag: normalizedTarget,
      version: null,
      isValidSemver: false,
      isPrerelease: false,
      isHighest: false,
      highestExistingTag,
    };
  }

  if (parsedTarget.isPrerelease) {
    return {
      tag: normalizedTarget,
      version: parsedTarget.normalized,
      isValidSemver: true,
      isPrerelease: true,
      isHighest: false,
      highestExistingTag,
    };
  }

  const isHighest =
    highestExistingTag === null || compareSemverTags(normalizedTarget, highestExistingTag) >= 0;

  return {
    tag: normalizedTarget,
    version: parsedTarget.normalized,
    isValidSemver: true,
    isPrerelease: false,
    isHighest,
    highestExistingTag,
  };
}

export function isHighestSemverTag(
  targetTag: string,
  existingTags: readonly string[],
): boolean {
  return evaluateLatestTag(targetTag, existingTags).isHighest;
}

interface CliOptions {
  tag?: string;
  tags: string[];
  releasesJson?: string;
  releasesJsonFile?: string;
  stdinJson: boolean;
  asJson: boolean;
  githubOutputPath?: string;
}

function parseArgs(argv: readonly string[]): CliOptions {
  let tag: string | undefined;
  const tags: string[] = [];
  let releasesJson: string | undefined;
  let releasesJsonFile: string | undefined;
  let stdinJson = false;
  let asJson = false;
  let githubOutputPath: string | undefined;
  const positional: string[] = [];

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]!;
    if (arg === "--stdin-json") {
      stdinJson = true;
    } else if (arg === "--json") {
      asJson = true;
    } else if (arg.startsWith("--tag=")) {
      tag = arg.slice("--tag=".length);
    } else if (arg === "--tag" && i + 1 < argv.length) {
      tag = argv[++i];
    } else if (arg.startsWith("--tags=")) {
      const value = arg.slice("--tags=".length);
      tags.push(...value.split(/[\s,]+/).filter(Boolean));
    } else if (arg === "--tags" && i + 1 < argv.length) {
      tags.push(...argv[++i]!.split(/[\s,]+/).filter(Boolean));
    } else if (arg.startsWith("--releases-json=")) {
      releasesJson = arg.slice("--releases-json=".length);
    } else if (arg === "--releases-json" && i + 1 < argv.length) {
      releasesJson = argv[++i];
    } else if (arg.startsWith("--releases-json-file=")) {
      releasesJsonFile = arg.slice("--releases-json-file=".length);
    } else if (arg === "--releases-json-file" && i + 1 < argv.length) {
      releasesJsonFile = argv[++i];
    } else if (arg.startsWith("--github-output=")) {
      githubOutputPath = arg.slice("--github-output=".length);
    } else if (arg === "--github-output" && i + 1 < argv.length) {
      githubOutputPath = argv[++i];
    } else if (!arg.startsWith("-")) {
      positional.push(arg);
    }
  }

  if (!tag && positional[0]) {
    tag = positional[0];
  }
  if (positional.length > 1) {
    tags.push(...positional.slice(1));
  }
  if (!tag && process.env.GITHUB_REF_NAME) {
    tag = process.env.GITHUB_REF_NAME;
  }

  return {
    tag,
    tags,
    releasesJson,
    releasesJsonFile,
    stdinJson,
    asJson,
    githubOutputPath,
  };
}

if (import.meta.main) {
  const opts = parseArgs(process.argv.slice(2));
  if (!opts.tag) {
    console.error(
      "Usage: bun run scripts/select-latest-tag.ts --tag <tag> [--tags <t1,t2>] [--releases-json <json>] [--releases-json-file <path>] [--stdin-json] [--json] [--github-output <path>]",
    );
    process.exit(1);
  }

  const existingTags: string[] = [...opts.tags];
  if (opts.releasesJson !== undefined) {
    existingTags.push(...parseGhReleaseListJson(opts.releasesJson));
  }
  if (opts.releasesJsonFile !== undefined) {
    existingTags.push(...parseGhReleaseListJson(readFileSync(opts.releasesJsonFile, "utf-8")));
  }
  if (opts.stdinJson) {
    const stdinContent = readFileSync(0, "utf-8");
    existingTags.push(...parseGhReleaseListJson(stdinContent));
  }

  const decision = evaluateLatestTag(opts.tag, existingTags);

  if (opts.githubOutputPath) {
    const lines = [
      `is_latest=${decision.isHighest ? "true" : "false"}`,
      `is_prerelease=${decision.isPrerelease ? "true" : "false"}`,
      `highest_existing_tag=${decision.highestExistingTag ?? ""}`,
    ];
    appendFileSync(opts.githubOutputPath, `${lines.join("\n")}\n`, "utf-8");
  }

  if (opts.asJson) {
    process.stdout.write(`${JSON.stringify(decision, null, 2)}\n`);
  } else {
    process.stdout.write(`${decision.isHighest ? "true" : "false"}\n`);
  }
}
