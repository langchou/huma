import type {
  AggregatedChangelogSection,
  DesktopUpdateState,
  Locale,
  RecentReleaseEntry,
} from "./types.ts";

export type CanonicalCategoryKey = "features" | "improvements" | "fixes" | "security" | "other";

export interface AggregatedChangelogResult {
  stackedCount: number;
  firstNewVersion: string;
  latestVersion: string;
  sections: AggregatedChangelogSection[];
}

interface ParsedSemver {
  major: number;
  minor: number;
  patch: number;
  prerelease: string[];
}

export function normalizeVersion(raw: string): string {
  return raw.trim().replace(/^v/i, "");
}

export function formatVersionTag(raw: string): string {
  const clean = normalizeVersion(raw);
  return clean ? `v${clean}` : "";
}

export function parseSemver(raw: string): ParsedSemver | null {
  const clean = normalizeVersion(raw);
  const match = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+.*)?$/.exec(clean);
  if (!match) {
    return null;
  }
  return {
    major: Number.parseInt(match[1], 10),
    minor: Number.parseInt(match[2], 10),
    patch: Number.parseInt(match[3], 10),
    prerelease: match[4] ? match[4].split(".") : [],
  };
}

export function compareSemver(a: string, b: string): number {
  const pa = parseSemver(a);
  const pb = parseSemver(b);
  if (!pa || !pb) {
    return normalizeVersion(a).localeCompare(normalizeVersion(b));
  }
  if (pa.major !== pb.major) return pa.major - pb.major;
  if (pa.minor !== pb.minor) return pa.minor - pb.minor;
  if (pa.patch !== pb.patch) return pa.patch - pb.patch;
  if (pa.prerelease.length === 0 && pb.prerelease.length === 0) return 0;
  if (pa.prerelease.length === 0) return 1;
  if (pb.prerelease.length === 0) return -1;

  const len = Math.max(pa.prerelease.length, pb.prerelease.length);
  for (let i = 0; i < len; i += 1) {
    const idA = pa.prerelease[i];
    const idB = pb.prerelease[i];
    if (idA === undefined) return -1;
    if (idB === undefined) return 1;
    const numA = /^\d+$/.test(idA) ? Number.parseInt(idA, 10) : null;
    const numB = /^\d+$/.test(idB) ? Number.parseInt(idB, 10) : null;
    if (numA !== null && numB !== null) {
      if (numA !== numB) return numA - numB;
    } else if (numA !== null) {
      return -1;
    } else if (numB !== null) {
      return 1;
    } else if (idA !== idB) {
      return idA.localeCompare(idB);
    }
  }
  return 0;
}

const CATEGORY_ORDER: CanonicalCategoryKey[] = [
  "features",
  "improvements",
  "fixes",
  "security",
  "other",
];

const CATEGORY_LABELS: Record<Locale, Record<CanonicalCategoryKey, string>> = {
  "zh-CN": {
    features: "新功能",
    improvements: "改进与优化",
    fixes: "问题修复",
    security: "安全增强",
    other: "其他变更",
  },
  en: {
    features: "Features",
    improvements: "Improvements",
    fixes: "Bug Fixes",
    security: "Security",
    other: "Other Changes",
  },
};

export function classifySectionHeading(heading: string): CanonicalCategoryKey {
  const h = heading.trim().toLowerCase();
  if (
    h.includes("security") ||
    h.includes("安全") ||
    h.includes("integrity") ||
    h.includes("trust")
  ) {
    return "security";
  }
  if (
    h.includes("fix") ||
    h.includes("bug") ||
    h.includes("修复") ||
    h.includes("缺陷")
  ) {
    return "fixes";
  }
  if (
    h.includes("improv") ||
    h.includes("chang") ||
    h.includes("perf") ||
    h.includes("optimi") ||
    h.includes("refactor") ||
    h.includes("改进") ||
    h.includes("优化") ||
    h.includes("变更") ||
    h.includes("增强")
  ) {
    return "improvements";
  }
  if (
    h.includes("feat") ||
    h.includes("added") ||
    h.includes("new") ||
    h.includes("highlight") ||
    h.includes("新功能") ||
    h.includes("新增")
  ) {
    return "features";
  }
  return "other";
}

export interface ParsedReleaseBullet {
  category: CanonicalCategoryKey;
  text: string;
}

export function parseChangelogMarkdown(markdown: string): ParsedReleaseBullet[] {
  const results: ParsedReleaseBullet[] = [];
  let currentCategory: CanonicalCategoryKey = "improvements";

  const lines = markdown.split(/\r?\n/);
  for (const rawLine of lines) {
    const line = rawLine.trim();
    if (!line) continue;

    const headingMatch = /^#{2,4}\s+(.+)$/.exec(line);
    if (headingMatch) {
      currentCategory = classifySectionHeading(headingMatch[1]);
      continue;
    }

    const bulletMatch = /^[-*•]\s+(.+)$/.exec(line);
    if (bulletMatch) {
      const cleaned = bulletMatch[1].trim();
      if (cleaned) {
        results.push({ category: currentCategory, text: cleaned });
      }
    }
  }

  return results;
}

/**
 * Aggregates multi-version changelog notes between `currentVersion` (exclusive)
 * and `targetVersion` (inclusive), matching Magpie's grouped multi-release view.
 */
export function aggregateChangelog(
  recentReleases: RecentReleaseEntry[],
  currentVersion: string,
  targetVersion: string,
  locale: Locale,
  fallbackNotes?: string,
): AggregatedChangelogResult {
  const targetClean = normalizeVersion(targetVersion);
  const currentClean = normalizeVersion(currentVersion);

  const matching = recentReleases
    .filter((rel) => {
      const v = normalizeVersion(rel.version || rel.tag);
      if (!v) return false;
      return compareSemver(v, currentClean) > 0 && compareSemver(v, targetClean) <= 0;
    })
    .sort((a, b) => compareSemver(b.version || b.tag, a.version || a.tag));

  const buckets = new Map<CanonicalCategoryKey, Array<{ text: string; version: string }>>();
  for (const key of CATEGORY_ORDER) {
    buckets.set(key, []);
  }

  if (matching.length > 0) {
    for (const rel of matching) {
      const verTag = formatVersionTag(rel.version || rel.tag);
      const rawMarkdown =
        rel.notesByLocale?.[locale] ??
        rel.notesByLocale?.en ??
        rel.notesByLocale?.["zh-CN"] ??
        rel.notes ??
        "";
      const parsed = parseChangelogMarkdown(rawMarkdown);
      for (const item of parsed) {
        buckets.get(item.category)!.push({
          text: item.text,
          version: verTag,
        });
      }
    }

    const oldest = matching[matching.length - 1];
    const newest = matching[0];
    const sections: AggregatedChangelogSection[] = [];
    for (const key of CATEGORY_ORDER) {
      const items = buckets.get(key)!;
      if (items.length > 0) {
        sections.push({
          title: CATEGORY_LABELS[locale][key],
          items,
        });
      }
    }

    return {
      stackedCount: matching.length,
      firstNewVersion: normalizeVersion(oldest.version || oldest.tag),
      latestVersion: normalizeVersion(newest.version || newest.tag),
      sections,
    };
  }

  // Fallback when only single-release localizedNotes is available
  const sections: AggregatedChangelogSection[] = [];
  if (fallbackNotes && fallbackNotes.trim()) {
    const parsed = parseChangelogMarkdown(fallbackNotes);
    const verTag = formatVersionTag(targetClean);
    for (const item of parsed) {
      buckets.get(item.category)!.push({ text: item.text, version: verTag });
    }
    for (const key of CATEGORY_ORDER) {
      const items = buckets.get(key)!;
      if (items.length > 0) {
        sections.push({
          title: CATEGORY_LABELS[locale][key],
          items,
        });
      }
    }
  }

  return {
    stackedCount: targetClean ? 1 : 0,
    firstNewVersion: targetClean,
    latestVersion: targetClean,
    sections,
  };
}

/**
 * Resolves the changelog display model from a DesktopUpdateState, preferring
 * backend-provided `aggregatedSections` (localized if needed) and falling back
 * cleanly to client-side `recentReleases` / `localizedNotes` parsing.
 */
export function resolveUpdateChangelog(
  state: DesktopUpdateState,
  locale: Locale,
): AggregatedChangelogResult {
  const latest = normalizeVersion(state.latestVersion ?? state.tagName ?? state.currentVersion);

  if (state.recentReleases && state.recentReleases.length > 0) {
    const computed = aggregateChangelog(
      state.recentReleases,
      state.currentVersion,
      latest,
      locale,
      state.localizedNotes,
    );
    if (computed.sections.length > 0) {
      return computed;
    }
  }

  if (state.aggregatedSections && state.aggregatedSections.length > 0) {
    // Re-localize section titles when backend emits canonical headings
    const sections = state.aggregatedSections.map((sec) => {
      const key = classifySectionHeading(sec.title);
      const title =
        key === "other" ? sec.title : CATEGORY_LABELS[locale][key];
      return {
        title,
        items: sec.items.map((item) => ({
          text: item.text,
          version: formatVersionTag(item.version),
        })),
      };
    });
    return {
      stackedCount: state.stackedCount ?? 1,
      firstNewVersion: normalizeVersion(state.firstNewVersion ?? latest),
      latestVersion: latest,
      sections,
    };
  }

  return aggregateChangelog(
    [],
    state.currentVersion,
    latest,
    locale,
    state.localizedNotes,
  );
}
