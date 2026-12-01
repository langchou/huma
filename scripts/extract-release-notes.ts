import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const DEFAULT_CHANGELOG_PATH = join(ROOT, "CHANGELOG.md");

export function normalizeReleaseTag(rawTag: string): string {
  return rawTag.trim().replace(/^refs\/tags\//i, "");
}

function toComparisonKey(rawTag: string): string {
  return normalizeReleaseTag(rawTag).replace(/^v/i, "").toLowerCase();
}

export function extractReleaseNotes(changelog: string, rawTag: string): string | null {
  const targetKey = toComparisonKey(rawTag);
  if (!targetKey) {
    return null;
  }

  const lines = changelog.split(/\r?\n/);
  let inCodeFence = false;
  let fenceChar = "";
  let capturing = false;
  const collected: string[] = [];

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
      if (capturing) {
        collected.push(line);
      }
      continue;
    }

    if (!inCodeFence) {
      const headingMatch = /^##\s+(.+)$/.exec(line);
      if (headingMatch) {
        if (capturing) {
          break;
        }
        const headingText = headingMatch[1]!.trim();
        const tokenMatch = /^\[?([^\]\s]+)\]?(?:\s|$)/.exec(headingText);
        const headingToken = tokenMatch?.[1];
        if (headingToken && toComparisonKey(headingToken) === targetKey) {
          capturing = true;
        }
        continue;
      }
    }

    if (capturing) {
      collected.push(line);
    }
  }

  if (!capturing) {
    return null;
  }

  // Strip trailing markdown link reference definitions (e.g. [v0.2.2]: https://...)
  while (collected.length > 0) {
    const last = collected[collected.length - 1]!.trim();
    if (last === "" || last === "---" || /^\[[^\]]+\]:\s+\S+/.test(last)) {
      collected.pop();
    } else {
      break;
    }
  }

  while (collected.length > 0 && collected[0]!.trim() === "") {
    collected.shift();
  }

  const body = collected.join("\n").trim();
  return body.length > 0 ? body : null;
}

export function buildFallbackReleaseNotes(rawTag: string): string {
  const tag = normalizeReleaseTag(rawTag) || "latest";
  return [
    "<!-- lang:en -->",
    "### What's New",
    "",
    `- Release ${tag}. See the commit history for full details.`,
    "<!-- /lang:en -->",
    "",
    "---",
    "",
    "<!-- lang:zh-CN -->",
    "### 更新内容",
    "",
    `- 发布 ${tag}。完整变更请查看提交记录。`,
    "<!-- /lang:zh-CN -->",
  ].join("\n");
}

interface CliOptions {
  tag?: string;
  outPath?: string;
  changelogPath: string;
  strict: boolean;
}

function parseArgs(argv: string[]): CliOptions {
  const positional: string[] = [];
  let tag: string | undefined;
  let outPath: string | undefined;
  let changelogPath = DEFAULT_CHANGELOG_PATH;
  let strict = false;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]!;
    if (arg === "--strict") {
      strict = true;
    } else if (arg.startsWith("--tag=")) {
      tag = arg.slice("--tag=".length);
    } else if (arg === "--tag" && i + 1 < argv.length) {
      tag = argv[++i];
    } else if (arg.startsWith("--out=")) {
      outPath = arg.slice("--out=".length);
    } else if (arg.startsWith("--outfile=")) {
      outPath = arg.slice("--outfile=".length);
    } else if ((arg === "--out" || arg === "--outfile" || arg === "-o") && i + 1 < argv.length) {
      outPath = argv[++i];
    } else if (arg.startsWith("--changelog=")) {
      changelogPath = resolve(ROOT, arg.slice("--changelog=".length));
    } else if (arg === "--changelog" && i + 1 < argv.length) {
      changelogPath = resolve(ROOT, argv[++i]!);
    } else if (!arg.startsWith("-")) {
      positional.push(arg);
    }
  }

  if (!tag && positional[0]) {
    tag = positional[0];
  }
  if (!outPath && positional[1]) {
    outPath = positional[1];
  }
  if (!tag && process.env.GITHUB_REF_NAME) {
    tag = process.env.GITHUB_REF_NAME;
  }

  return { tag, outPath, changelogPath, strict };
}

if (import.meta.main) {
  const opts = parseArgs(process.argv.slice(2));
  if (!opts.tag) {
    console.error("Usage: bun run scripts/extract-release-notes.ts <tag> [--out <path>] [--changelog <path>] [--strict]");
    process.exit(1);
  }

  const normalizedTag = normalizeReleaseTag(opts.tag);
  let extracted: string | null = null;
  if (existsSync(opts.changelogPath)) {
    const content = readFileSync(opts.changelogPath, "utf-8");
    extracted = extractReleaseNotes(content, normalizedTag);
  }

  if (!extracted) {
    if (opts.strict) {
      console.error(`No release notes section found for ${normalizedTag} in ${opts.changelogPath}`);
      process.exit(1);
    }
    extracted = buildFallbackReleaseNotes(normalizedTag);
    if (opts.outPath) {
      console.error(`Note: no section for ${normalizedTag} in ${opts.changelogPath}; wrote fallback release notes.`);
    }
  }

  const finalOutput = `${extracted}\n`;
  if (opts.outPath) {
    const resolvedOut = resolve(process.cwd(), opts.outPath);
    mkdirSync(dirname(resolvedOut), { recursive: true });
    writeFileSync(resolvedOut, finalOutput, "utf-8");
    console.log(`Extracted release notes for ${normalizedTag} -> ${resolvedOut} (${Buffer.byteLength(finalOutput, "utf-8")} bytes)`);
  } else {
    process.stdout.write(finalOutput);
  }
}
