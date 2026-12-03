import { afterEach, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmodSync,
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildReleaseManifest,
  collectReleaseArtifacts,
  DEFAULT_RECENT_RELEASES_LIMIT,
  extractNotesByLocale,
  formatSha256Sums,
  generateReleaseManifestFiles,
  normalizeCanonicalTag,
  parseRecentReleasesFromChangelog,
  parseSha256Sums,
  RELEASE_MANIFEST_SCHEMA_VERSION,
  UNIFIED_CHECKSUMS_FILENAME,
  validateRepoSlug,
  verifyLegacyChecksums,
} from "../../../scripts/generate-release-manifest.ts";
import {
  computeExplicitDmgSizeMb,
  normalizeDesktopArch,
  normalizeDesktopPlatform,
  resolveDesktopTarget,
} from "../../../scripts/build-desktop.ts";
import {
  compareSemverTags,
  evaluateLatestTag,
  extractPublishedStableTags,
  isHighestSemverTag,
  isPrereleaseSemverTag,
  parseGhReleaseListJson,
  parseSemverTag,
} from "../../../scripts/select-latest-tag.ts";

const REPO_ROOT = resolve(import.meta.dir, "../../..");
const tempDirs: string[] = [];

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function sha256Hex(content: string | Uint8Array): string {
  return createHash("sha256").update(content).digest("hex");
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("extractNotesByLocale", () => {
  test("extracts paired <!-- lang:en --> and <!-- lang:zh-CN --> comment blocks", () => {
    const body = [
      "<!-- lang:en -->",
      "### What's New",
      "",
      "- Added atomic draft-then-publish releases.",
      "<!-- /lang:en -->",
      "",
      "---",
      "",
      "<!-- lang:zh-CN -->",
      "### 更新内容",
      "",
      "- 新增原子草稿再发布流水线。",
      "<!-- /lang:zh-CN -->",
    ].join("\n");

    const localized = extractNotesByLocale(body);
    expect(localized.en).toBe("### What's New\n\n- Added atomic draft-then-publish releases.");
    expect(localized["zh-CN"]).toBe("### 更新内容\n\n- 新增原子草稿再发布流水线。");
  });

  test("supports Magpie-style single <!-- lang:zh --> divider", () => {
    const body = [
      "### Highlights",
      "- Faster incremental sync",
      "",
      "<!-- lang:zh -->",
      "",
      "### 核心更新",
      "- 更快的增量同步",
    ].join("\n");

    const localized = extractNotesByLocale(body);
    expect(localized.en).toBe("### Highlights\n- Faster incremental sync");
    expect(localized["zh-CN"]).toBe("### 核心更新\n- 更快的增量同步");
  });

  test("supports bilingual markdown headings while ignoring fenced code blocks", () => {
    const body = [
      "## What's New",
      "- Added `latest.json`",
      "```md",
      "## 更新内容",
      "ignored inside code block",
      "```",
      "",
      "## 更新内容",
      "- 新增 `latest.json`",
    ].join("\n");

    const localized = extractNotesByLocale(body);
    expect(localized.en).toContain("Added `latest.json`");
    expect(localized.en).toContain("ignored inside code block");
    expect(localized["zh-CN"]).toBe("- 新增 `latest.json`");
  });

  test("falls back cleanly for single-locale blocks, monolingual notes, and empty text", () => {
    const enOnly = "<!-- lang:en -->\n- Only English\n<!-- /lang:en -->";
    expect(extractNotesByLocale(enOnly)).toEqual({
      en: "- Only English",
      "zh-CN": "- Only English",
    });

    const monolingual = "- Plain release note";
    expect(extractNotesByLocale(monolingual)).toEqual({
      en: "- Plain release note",
      "zh-CN": "- Plain release note",
    });

    expect(extractNotesByLocale("   \n  ")).toEqual({ en: "", "zh-CN": "" });
  });
});

describe("SHA256SUMS formatting & parsing", () => {
  test("formats sorted GNU sha256sum lines and roundtrips cleanly", () => {
    const h1 = sha256Hex("cli-arm64");
    const h2 = sha256Hex("app-arm64");
    const h3 = sha256Hex("install-sh");

    const formatted = formatSha256Sums([
      { name: "install.sh", size: 10, sha256: h3.toUpperCase() },
      { name: "huma-darwin-arm64", size: 9, sha256: h1 },
      { name: "Huma-darwin-arm64.zip", size: 9, sha256: h2 },
    ]);

    expect(formatted).toBe(
      [
        `${h2}  Huma-darwin-arm64.zip`,
        `${h1}  huma-darwin-arm64`,
        `${h3}  install.sh`,
      ].join("\n") + "\n",
    );

    const parsed = parseSha256Sums(`# comment\n${formatted}\n${h1} *./huma-linux-x64\n`);
    expect(parsed.get("Huma-darwin-arm64.zip")).toBe(h2);
    expect(parsed.get("huma-darwin-arm64")).toBe(h1);
    expect(parsed.get("install.sh")).toBe(h3);
    expect(parsed.get("huma-linux-x64")).toBe(h1);
  });
});

describe("buildReleaseManifest & validation", () => {
  test("builds stable schema v1 manifest with sorted assets and canonical URLs", () => {
    const hCli = sha256Hex("binary-bytes");
    const hApp = sha256Hex("zip-bytes");

    const manifest = buildReleaseManifest({
      tag: "refs/tags/v0.2.7",
      repo: "langchou/huma",
      publishedAt: "2026-12-02T12:00:00.000Z",
      notes: "<!-- lang:en -->\n- Fast updates\n<!-- /lang:en -->\n\n<!-- lang:zh-CN -->\n- 极速更新\n<!-- /lang:zh-CN -->",
      artifacts: [
        { name: "huma-darwin-arm64", size: 12345, sha256: hCli },
        { name: "Huma-darwin-arm64.zip", size: 23456, sha256: hApp },
      ],
    });

    expect(manifest.schemaVersion).toBe(RELEASE_MANIFEST_SCHEMA_VERSION);
    expect(manifest.version).toBe("0.2.7");
    expect(manifest.tag).toBe("v0.2.7");
    expect(manifest.name).toBe("Huma v0.2.7");
    expect(manifest.publishedAt).toBe("2026-12-02T12:00:00.000Z");
    expect(manifest.releaseUrl).toBe("https://github.com/langchou/huma/releases/tag/v0.2.7");
    expect(manifest.checksumsFile).toBe(UNIFIED_CHECKSUMS_FILENAME);
    expect(manifest.notesByLocale).toEqual({
      en: "- Fast updates",
      "zh-CN": "- 极速更新",
    });
    expect(Object.keys(manifest.assets)).toEqual([
      "Huma-darwin-arm64.zip",
      "huma-darwin-arm64",
    ]);
    expect(manifest.assets["huma-darwin-arm64"]).toEqual({
      url: "https://github.com/langchou/huma/releases/download/v0.2.7/huma-darwin-arm64",
      size: 12345,
      sha256: hCli,
    });
    expect(manifest.assets["Huma-darwin-arm64.zip"]).toEqual({
      url: "https://github.com/langchou/huma/releases/download/v0.2.7/Huma-darwin-arm64.zip",
      size: 23456,
      sha256: hApp,
    });
  });

  test("validates repository slugs and canonicalizes tags", () => {
    expect(validateRepoSlug("langchou/huma")).toBe("langchou/huma");
    expect(() => validateRepoSlug("../evil")).toThrow();
    expect(() => validateRepoSlug("only-owner")).toThrow();

    expect(normalizeCanonicalTag("0.2.7")).toEqual({ tag: "v0.2.7", version: "0.2.7" });
    expect(normalizeCanonicalTag("V0.2.7-rc.1")).toEqual({
      tag: "v0.2.7-rc.1",
      version: "0.2.7-rc.1",
    });
    expect(() => normalizeCanonicalTag("")).toThrow();
    expect(() => normalizeCanonicalTag("v0.2.7/evil")).toThrow();
  });
});

describe("generateReleaseManifestFiles", () => {
  test("writes unified SHA256SUMS + latest.json while preserving legacy checksums untouched", () => {
    const distDir = makeTempDir("huma-release-dist-");
    const files: Record<string, string> = {
      "huma-darwin-arm64": "darwin-arm64-binary",
      "huma-darwin-x64": "darwin-x64-binary",
      "huma-linux-x64": "linux-x64-binary",
      "huma-linux-arm64": "linux-arm64-binary",
      "huma-windows-x64.exe": "windows-x64-binary",
      "Huma-darwin-arm64.dmg": "dmg-arm64-bytes",
      "Huma-darwin-arm64.zip": "zip-arm64-bytes",
      "Huma-darwin-x64.dmg": "dmg-x64-bytes",
      "Huma-darwin-x64.zip": "zip-x64-bytes",
      "install.sh": "#!/usr/bin/env sh\necho hi\n",
    };

    for (const [name, content] of Object.entries(files)) {
      writeFileSync(join(distDir, name), content, "utf-8");
    }
    // Hidden file & subdirectory should be ignored
    writeFileSync(join(distDir, ".DS_Store"), "ignore-me", "utf-8");
    mkdirSync(join(distDir, "nested"), { recursive: true });
    writeFileSync(join(distDir, "nested", "ignored.txt"), "nested", "utf-8");

    const legacyCliChecksums = [
      `${sha256Hex(files["huma-darwin-arm64"]!)}  huma-darwin-arm64`,
      `${sha256Hex(files["huma-darwin-x64"]!)}  huma-darwin-x64`,
      `${sha256Hex(files["huma-linux-arm64"]!)}  huma-linux-arm64`,
      `${sha256Hex(files["huma-linux-x64"]!)}  huma-linux-x64`,
      `${sha256Hex(files["huma-windows-x64.exe"]!)}  huma-windows-x64.exe`,
    ].join("\n") + "\n";

    const legacyMacChecksums = [
      `${sha256Hex(files["Huma-darwin-arm64.dmg"]!)}  Huma-darwin-arm64.dmg`,
      `${sha256Hex(files["Huma-darwin-arm64.zip"]!)}  Huma-darwin-arm64.zip`,
      `${sha256Hex(files["Huma-darwin-x64.dmg"]!)}  Huma-darwin-x64.dmg`,
      `${sha256Hex(files["Huma-darwin-x64.zip"]!)}  Huma-darwin-x64.zip`,
    ].join("\n") + "\n";

    writeFileSync(join(distDir, "checksums.txt"), legacyCliChecksums, "utf-8");
    writeFileSync(join(distDir, "checksums-macos-app.txt"), legacyMacChecksums, "utf-8");

    const result = generateReleaseManifestFiles({
      distDir,
      tag: "v0.2.6",
      changelogPath: join(REPO_ROOT, "CHANGELOG.md"),
      strictNotes: true,
      publishedAt: "2026-12-02T16:00:00.000Z",
      verifyLegacyChecksums: true,
      requireFiles: [
        ...Object.keys(files),
        "checksums.txt",
        "checksums-macos-app.txt",
        "SHA256SUMS",
        "latest.json",
      ],
    });

    // Legacy checksum files remain byte-for-byte untouched
    expect(readFileSync(join(distDir, "checksums.txt"), "utf-8")).toBe(legacyCliChecksums);
    expect(readFileSync(join(distDir, "checksums-macos-app.txt"), "utf-8")).toBe(legacyMacChecksums);

    // Unified SHA256SUMS covers every downloadable artifact and excludes checksum/manifest metadata
    const sumsMap = parseSha256Sums(readFileSync(result.checksumsPath, "utf-8"));
    expect(sumsMap.size).toBe(Object.keys(files).length);
    expect(sumsMap.has("SHA256SUMS")).toBe(false);
    expect(sumsMap.has("latest.json")).toBe(false);
    expect(sumsMap.has("checksums.txt")).toBe(false);
    expect(sumsMap.has("checksums-macos-app.txt")).toBe(false);
    expect(sumsMap.has(".DS_Store")).toBe(false);

    for (const [name, content] of Object.entries(files)) {
      const expectedHash = sha256Hex(content);
      expect(sumsMap.get(name)).toBe(expectedHash);
      expect(result.manifest.assets[name]).toEqual({
        url: `https://github.com/langchou/huma/releases/download/v0.2.6/${encodeURIComponent(name)}`,
        size: Buffer.byteLength(content, "utf-8"),
        sha256: expectedHash,
      });
    }

    // Bilingual release notes extracted cleanly from repo CHANGELOG.md
    const writtenManifest = JSON.parse(readFileSync(result.manifestPath, "utf-8"));
    expect(writtenManifest).toEqual(result.manifest);
    expect(writtenManifest.notesByLocale.en).toContain("Official Huma bird logo");
    expect(writtenManifest.notesByLocale["zh-CN"]).toContain("全面启用 Huma 专属鸟形 Logo");

    // Re-running on the same distDir is idempotent (excludes existing SHA256SUMS & latest.json)
    const rerun = generateReleaseManifestFiles({
      distDir,
      tag: "v0.2.6",
      changelogPath: join(REPO_ROOT, "CHANGELOG.md"),
      strictNotes: true,
      publishedAt: "2026-12-02T16:00:00.000Z",
      verifyLegacyChecksums: true,
    });
    expect(rerun.manifest).toEqual(result.manifest);
    expect(rerun.checksumsContent).toBe(result.checksumsContent);
  });

  test("fails fast on legacy checksum mismatch, missing required files, or missing strict notes", () => {
    const distDir = makeTempDir("huma-release-err-");
    writeFileSync(join(distDir, "huma-linux-x64"), "real-binary", "utf-8");
    writeFileSync(
      join(distDir, "checksums.txt"),
      `${"0".repeat(64)}  huma-linux-x64\n`,
      "utf-8",
    );

    const artifacts = collectReleaseArtifacts(distDir);
    expect(() => verifyLegacyChecksums(distDir, artifacts)).toThrow(/SHA-256 mismatch/);

    writeFileSync(
      join(distDir, "checksums.txt"),
      `${sha256Hex("real-binary")}  huma-linux-x64\n`,
      "utf-8",
    );
    expect(() =>
      generateReleaseManifestFiles({
        distDir,
        tag: "v9.9.9",
        changelogPath: join(REPO_ROOT, "CHANGELOG.md"),
        strictNotes: true,
      }),
    ).toThrow(/No release notes section found/);

    expect(() =>
      generateReleaseManifestFiles({
        distDir,
        tag: "v9.9.9",
        notes: "- test",
        requireFiles: ["huma-linux-x64", "Huma-darwin-arm64.zip"],
      }),
    ).toThrow(/Missing required release files.*Huma-darwin-arm64\.zip/);
  });

  test("CLI entrypoint generates SHA256SUMS and latest.json from --notes-file", () => {
    const workDir = makeTempDir("huma-release-cli-");
    const distDir = join(workDir, "dist");
    mkdirSync(distDir, { recursive: true });
    writeFileSync(join(distDir, "huma-darwin-arm64"), "cli-bytes", "utf-8");
    writeFileSync(join(distDir, "Huma-darwin-arm64.zip"), "app-bytes", "utf-8");
    const notesPath = join(workDir, "notes.md");
    writeFileSync(
      notesPath,
      "<!-- lang:en -->\n- EN note\n<!-- /lang:en -->\n<!-- lang:zh-CN -->\n- 中文说明\n<!-- /lang:zh-CN -->\n",
      "utf-8",
    );

    const proc = Bun.spawnSync(
      [
        process.execPath,
        "run",
        join(REPO_ROOT, "scripts", "generate-release-manifest.ts"),
        "--dist-dir",
        distDir,
        "--tag",
        "v0.2.7",
        "--notes-file",
        notesPath,
        "--published-at",
        "2026-12-02T18:00:00.000Z",
        "--require-files",
        "huma-darwin-arm64,Huma-darwin-arm64.zip,SHA256SUMS,latest.json",
      ],
      { cwd: REPO_ROOT, stdout: "pipe", stderr: "pipe" },
    );

    expect(proc.exitCode).toBe(0);
    const manifest = JSON.parse(readFileSync(join(distDir, "latest.json"), "utf-8"));
    expect(manifest.tag).toBe("v0.2.7");
    expect(manifest.version).toBe("0.2.7");
    expect(manifest.notesByLocale).toEqual({ en: "- EN note", "zh-CN": "- 中文说明" });
    expect(Object.keys(manifest.assets)).toEqual([
      "Huma-darwin-arm64.zip",
      "huma-darwin-arm64",
    ]);
  });
});

describe("semver-safe Latest selector (select-latest-tag.ts)", () => {
  test("parses and compares SemVer 2.0.0 tags strictly", () => {
    expect(parseSemverTag("v0.2.7")).toMatchObject({
      major: 0,
      minor: 2,
      patch: 7,
      isPrerelease: false,
      normalized: "0.2.7",
    });
    expect(parseSemverTag("refs/tags/v1.0.0-rc.2+build.9")).toMatchObject({
      major: 1,
      minor: 0,
      patch: 0,
      prerelease: ["rc", 2],
      build: ["build", "9"],
      isPrerelease: true,
    });
    expect(parseSemverTag("nightly")).toBeNull();
    expect(parseSemverTag("v01.2.3")).toBeNull();

    expect(compareSemverTags("v0.2.10", "v0.2.9")).toBe(1);
    expect(compareSemverTags("v0.2.7+a", "v0.2.7+b")).toBe(0);
    expect(compareSemverTags("v1.0.0-alpha", "v1.0.0-alpha.1")).toBe(-1);
    expect(compareSemverTags("v1.0.0-alpha.1", "v1.0.0-alpha.beta")).toBe(-1);
    expect(compareSemverTags("v1.0.0-beta.2", "v1.0.0-beta.11")).toBe(-1);
    expect(compareSemverTags("v1.0.0-rc.1", "v1.0.0")).toBe(-1);
    expect(isPrereleaseSemverTag("v0.2.7-beta.1")).toBe(true);
    expect(isPrereleaseSemverTag("v0.2.7")).toBe(false);
  });

  test("handles normal releases, reruns of old tags, prereleases, and concurrent newer tags", () => {
    // Newest stable tag -> Latest
    expect(isHighestSemverTag("v0.2.7", ["v0.2.5", "v0.2.6"])).toBe(true);
    // First release ever -> Latest
    expect(isHighestSemverTag("v0.1.0", [])).toBe(true);
    // Rerun of current highest tag -> remains Latest
    expect(isHighestSemverTag("v0.2.7", ["v0.2.5", "v0.2.6", "v0.2.7"])).toBe(true);
    // Rerun of older tag -> MUST NOT clobber Latest
    expect(evaluateLatestTag("v0.2.5", ["v0.2.5", "v0.2.6", "v0.2.7"])).toEqual({
      tag: "v0.2.5",
      version: "0.2.5",
      isValidSemver: true,
      isPrerelease: false,
      isHighest: false,
      highestExistingTag: "v0.2.7",
    });
    // Concurrent newer tag published while v0.2.7 was building -> v0.2.7 is NOT highest
    expect(evaluateLatestTag("v0.2.7", ["v0.2.6", "v0.2.8"])).toEqual({
      tag: "v0.2.7",
      version: "0.2.7",
      isValidSemver: true,
      isPrerelease: false,
      isHighest: false,
      highestExistingTag: "v0.2.8",
    });
    // Prerelease target NEVER becomes Latest even if numerically higher or alone
    expect(isHighestSemverTag("v0.3.0-rc.1", ["v0.2.6"])).toBe(false);
    expect(isHighestSemverTag("v0.1.0-alpha.1", [])).toBe(false);
    // Existing prerelease / non-semver tags do NOT block stable release
    expect(isHighestSemverTag("v0.2.7", ["v0.2.6", "v0.3.0-rc.1", "nightly"])).toBe(true);
    // Non-semver target never becomes Latest
    expect(isHighestSemverTag("nightly", ["v0.2.6"])).toBe(false);
  });

  test("filters draft and prerelease entries from gh release list JSON", () => {
    const raw = JSON.stringify([
      { tagName: "v0.2.9", isDraft: true, isPrerelease: false },
      { tagName: "v0.2.8-rc.1", isDraft: false, isPrerelease: true },
      { tagName: "v0.2.8", isDraft: false, isPrerelease: true },
      { tagName: "v0.2.6", isDraft: false, isPrerelease: false },
      { tagName: "v0.2.5", isDraft: false, isPrerelease: false },
      { tagName: "nightly", isDraft: false, isPrerelease: false },
    ]);

    const stableTags = parseGhReleaseListJson(raw);
    expect(stableTags).toEqual(["v0.2.6", "v0.2.5"]);
    expect(isHighestSemverTag("v0.2.7", stableTags)).toBe(true);

    // Also supports GitHub REST snake_case payloads
    expect(
      extractPublishedStableTags([
        { tag_name: "v0.3.0", draft: true, prerelease: false },
        { tag_name: "v0.2.6", draft: false, prerelease: false },
      ]),
    ).toEqual(["v0.2.6"]);
  });

  test("CLI supports --stdin-json, --json, and --github-output", () => {
    const workDir = makeTempDir("huma-select-latest-");
    const ghOutput = join(workDir, "github_output.txt");
    const releasesJson = JSON.stringify([
      { tagName: "v0.2.6", isDraft: false, isPrerelease: false },
      { tagName: "v0.2.8", isDraft: false, isPrerelease: false },
      { tagName: "v0.3.0", isDraft: true, isPrerelease: false },
    ]);

    const proc = Bun.spawnSync(
      [
        process.execPath,
        "run",
        join(REPO_ROOT, "scripts", "select-latest-tag.ts"),
        "--tag",
        "v0.2.7",
        "--stdin-json",
        "--json",
        "--github-output",
        ghOutput,
      ],
      {
        cwd: REPO_ROOT,
        stdin: new TextEncoder().encode(releasesJson),
        stdout: "pipe",
        stderr: "pipe",
      },
    );

    expect(proc.exitCode).toBe(0);
    const parsed = JSON.parse(proc.stdout.toString());
    expect(parsed.isHighest).toBe(false);
    expect(parsed.isPrerelease).toBe(false);
    expect(parsed.highestExistingTag).toBe("v0.2.8");

    const outputFile = readFileSync(ghOutput, "utf-8");
    expect(outputFile).toContain("is_latest=false\n");
    expect(outputFile).toContain("is_prerelease=false\n");
    expect(outputFile).toContain("highest_existing_tag=v0.2.8\n");
  });
});

describe("parseRecentReleasesFromChangelog (multi-version recentReleases)", () => {
  test("extracts newest-first releases <= upToTag across v0.2.1..v0.3.0 with dates and bilingual notes", () => {
    const syntheticChangelog = [
      "# Changelog",
      "",
      "## [Unreleased]",
      "- Work in progress",
      "",
      "## [v0.3.1] - 2026-12-10",
      "<!-- lang:en -->",
      "- Future release excluded when upToTag=v0.3.0",
      "<!-- /lang:en -->",
      "<!-- lang:zh-CN -->",
      "- 未来版本（不应包含在 v0.3.0 中）",
      "<!-- /lang:zh-CN -->",
      "",
      "## [v0.3.0] - 2026-12-02",
      "<!-- lang:en -->",
      "### Features",
      "- Cross-platform Tauri v2 desktop app",
      "```md",
      "## [v9.9.9] - 2099-01-01",
      "- Fake heading inside fenced code block",
      "```",
      "<!-- /lang:en -->",
      "<!-- lang:zh-CN -->",
      "### 新功能",
      "- 全新跨平台 Tauri v2 桌面应用",
      "<!-- /lang:zh-CN -->",
      "",
      "## [v0.2.7] - 2026-12-02",
      "<!-- lang:en -->",
      "- Native macOS updater",
      "<!-- /lang:en -->",
      "<!-- lang:zh-CN -->",
      "- 原生 macOS 更新器",
      "<!-- /lang:zh-CN -->",
      "",
      "## [v0.2.1]",
      "<!-- lang:en -->",
      "- Zero-server R2 mount",
      "<!-- /lang:en -->",
      "<!-- lang:zh-CN -->",
      "- 零服务端 R2 挂载",
      "<!-- /lang:zh-CN -->",
      "",
      "[v0.2.1]: https://github.com/langchou/huma/releases/tag/v0.2.1",
    ].join("\n");

    const parsed = parseRecentReleasesFromChangelog(syntheticChangelog, 25, "v0.3.0");
    expect(parsed.map((r) => r.tag)).toEqual(["v0.3.0", "v0.2.7", "v0.2.1"]);
    expect(parsed.map((r) => r.version)).toEqual(["0.3.0", "0.2.7", "0.2.1"]);
    expect(parsed[0]).toEqual({
      version: "0.3.0",
      tag: "v0.3.0",
      date: "2026-12-02",
      notesByLocale: {
        en: "### Features\n- Cross-platform Tauri v2 desktop app\n```md\n## [v9.9.9] - 2099-01-01\n- Fake heading inside fenced code block\n```",
        "zh-CN": "### 新功能\n- 全新跨平台 Tauri v2 桌面应用",
      },
    });
    // Missing date in heading omits `date` cleanly, and link ref definitions are stripped
    expect(parsed[2]!.date).toBeUndefined();
    expect(parsed[2]!.notesByLocale.en).toBe("- Zero-server R2 mount");
    expect(parsed[2]!.notesByLocale["zh-CN"]).toBe("- 零服务端 R2 挂载");

    // Enforces maxCount cap
    const capped = parseRecentReleasesFromChangelog(syntheticChangelog, 2, "v0.3.0");
    expect(capped.map((r) => r.tag)).toEqual(["v0.3.0", "v0.2.7"]);
    expect(parseRecentReleasesFromChangelog(syntheticChangelog, 0, "v0.3.0")).toEqual([]);
  });

  test("caps at 25 releases by default and parses real repo CHANGELOG.md cleanly", () => {
    const manySections: string[] = ["# Changelog"];
    for (let i = 30; i >= 1; i -= 1) {
      manySections.push(`## [v0.1.${i}] - 2026-11-${String(Math.min(i, 28)).padStart(2, "0")}`);
      manySections.push(`- Change #${i}`);
    }
    const recent25 = parseRecentReleasesFromChangelog(manySections.join("\n"));
    expect(recent25).toHaveLength(DEFAULT_RECENT_RELEASES_LIMIT);
    expect(recent25[0]!.tag).toBe("v0.1.30");
    expect(recent25[24]!.tag).toBe("v0.1.6");

    const repoChangelog = readFileSync(join(REPO_ROOT, "CHANGELOG.md"), "utf-8");
    const upTo026 = parseRecentReleasesFromChangelog(repoChangelog, 25, "v0.2.6");
    expect(upTo026[0]!.tag).toBe("v0.2.6");
    expect(upTo026.some((r) => r.tag === "v0.2.7")).toBe(false);
    expect(upTo026.map((r) => r.tag)).toContain("v0.2.1");
    expect(upTo026[0]!.notesByLocale.en).toContain("Official Huma bird logo");
    expect(upTo026[0]!.notesByLocale["zh-CN"]).toContain("全面启用 Huma 专属鸟形 Logo");
  });

  test("generateReleaseManifestFiles embeds recentReleases when --changelog is provided", () => {
    const workDir = makeTempDir("huma-recent-manifest-");
    const distDir = join(workDir, "dist");
    mkdirSync(distDir, { recursive: true });
    writeFileSync(join(distDir, "huma-darwin-arm64"), "cli-arm64");
    writeFileSync(join(distDir, "Huma-darwin-arm64.zip"), "mac-zip");
    writeFileSync(join(distDir, "Huma-windows-x64-setup.exe"), "win-setup");
    writeFileSync(join(distDir, "Huma-linux-x64.AppImage"), "linux-appimage");
    writeFileSync(join(distDir, "Huma-linux-x64.deb"), "linux-deb");
    writeFileSync(join(distDir, "install-desktop.sh"), "#!/usr/bin/env sh\n");

    const changelogPath = join(workDir, "CHANGELOG.md");
    writeFileSync(
      changelogPath,
      [
        "# Changelog",
        "## [v0.3.0] - 2026-12-02",
        "<!-- lang:en -->\n### Features\n- Tauri v2 Desktop\n<!-- /lang:en -->",
        "<!-- lang:zh-CN -->\n### 新功能\n- Tauri v2 桌面端\n<!-- /lang:zh-CN -->",
        "## [v0.2.7] - 2026-12-01",
        "<!-- lang:en -->\n### Improvements\n- Resilient updater\n<!-- /lang:en -->",
        "<!-- lang:zh-CN -->\n### 改进与优化\n- 高可靠更新器\n<!-- /lang:zh-CN -->",
        "## [v0.2.6] - 2026-11-30",
        "<!-- lang:en -->\n- Bird logo\n<!-- /lang:en -->",
        "<!-- lang:zh-CN -->\n- 鸟形 Logo\n<!-- /lang:zh-CN -->",
      ].join("\n"),
      "utf-8",
    );
    const notesPath = join(workDir, "release-notes.md");
    writeFileSync(
      notesPath,
      "<!-- lang:en -->\n### Features\n- Tauri v2 Desktop\n<!-- /lang:en -->\n<!-- lang:zh-CN -->\n### 新功能\n- Tauri v2 桌面端\n<!-- /lang:zh-CN -->\n",
      "utf-8",
    );

    const proc = Bun.spawnSync(
      [
        process.execPath,
        "run",
        join(REPO_ROOT, "scripts", "generate-release-manifest.ts"),
        "--dist-dir",
        distDir,
        "--tag",
        "v0.3.0",
        "--notes-file",
        notesPath,
        "--changelog",
        changelogPath,
        "--published-at",
        "2026-12-02T18:00:00.000Z",
        "--require-files",
        "huma-darwin-arm64,Huma-darwin-arm64.zip,Huma-windows-x64-setup.exe,Huma-linux-x64.AppImage,Huma-linux-x64.deb,install-desktop.sh,SHA256SUMS,latest.json",
      ],
      { cwd: REPO_ROOT, stdout: "pipe", stderr: "pipe" },
    );

    expect(proc.exitCode).toBe(0);
    const manifest = JSON.parse(readFileSync(join(distDir, "latest.json"), "utf-8"));
    expect(manifest.schemaVersion).toBe(1);
    expect(manifest.recentReleases.map((r: { tag: string }) => r.tag)).toEqual([
      "v0.3.0",
      "v0.2.7",
      "v0.2.6",
    ]);
    expect(manifest.recentReleases[0].date).toBe("2026-12-02");
    expect(manifest.recentReleases[1].notesByLocale["zh-CN"]).toContain("高可靠更新器");
    expect(manifest.assets["Huma-windows-x64-setup.exe"]).toBeDefined();
    expect(manifest.assets["Huma-linux-x64.AppImage"]).toBeDefined();
    expect(manifest.assets["Huma-linux-x64.deb"]).toBeDefined();
    expect(manifest.assets["install-desktop.sh"]).toBeDefined();
  });
});

describe("build-desktop.ts target resolution & install-desktop.sh verification", () => {
  test("resolves cross-platform Rust/Bun targets and DMG sizing", () => {
    expect(normalizeDesktopPlatform("macos")).toBe("darwin");
    expect(normalizeDesktopPlatform("windows")).toBe("win32");
    expect(normalizeDesktopPlatform("linux")).toBe("linux");
    expect(normalizeDesktopArch("aarch64")).toBe("arm64");
    expect(normalizeDesktopArch("x86_64")).toBe("x64");

    expect(resolveDesktopTarget("darwin", "arm64")).toMatchObject({
      rustTarget: "aarch64-apple-darwin",
      bunTarget: "bun-darwin-arm64",
      cliBinaryName: "huma",
      tauriBundles: ["app"],
      expectedArtifacts: ["Huma-darwin-arm64.dmg", "Huma-darwin-arm64.zip"],
    });
    expect(resolveDesktopTarget("darwin", "x64")).toMatchObject({
      rustTarget: "x86_64-apple-darwin",
      bunTarget: "bun-darwin-x64",
      cliBinaryName: "huma",
      tauriBundles: ["app"],
    });
    expect(resolveDesktopTarget("win32", "x64")).toMatchObject({
      rustTarget: "x86_64-pc-windows-msvc",
      bunTarget: "bun-windows-x64",
      cliBinaryName: "huma.exe",
      tauriBundles: ["nsis"],
      expectedArtifacts: ["Huma-windows-x64-setup.exe"],
    });
    expect(resolveDesktopTarget("linux", "x64")).toMatchObject({
      rustTarget: "x86_64-unknown-linux-gnu",
      bunTarget: "bun-linux-x64",
      cliBinaryName: "huma",
      tauriBundles: ["appimage", "deb"],
      expectedArtifacts: ["Huma-linux-x64.AppImage", "Huma-linux-x64.deb"],
    });
    expect(() => resolveDesktopTarget("win32", "arm64")).toThrow(/Unsupported desktop build target/);
    expect(computeExplicitDmgSizeMb(5 * 1024 * 1024)).toBe(96);
    expect(computeExplicitDmgSizeMb(80 * 1024 * 1024)).toBe(144);
  });

  test("install-desktop.sh installs atomically, verifies codesign, rejects symlinks, strips quarantine, syncs bundled CLI, and fails closed on bad SHA-256", async () => {
    const scriptPath = join(REPO_ROOT, "scripts", "install-desktop.sh");
    const scriptText = readFileSync(scriptPath, "utf-8");
    expect(scriptText).toContain("--proto '=https' --tlsv1.2");
    expect(scriptText).toContain("codesign --verify --deep --strict");
    expect(scriptText).toContain('[ -L "$extracted_app" ]');
    expect(scriptText).toContain('[ -L "$dest_app" ]');
    expect(scriptText).toContain('[ -L "${BIN_DIR}/huma" ]');

    const shCheck = Bun.spawnSync(["sh", "-n", scriptPath], { stdout: "pipe", stderr: "pipe" });
    expect(shCheck.exitCode).toBe(0);

    if (process.platform !== "darwin") {
      return;
    }

    const workDir = makeTempDir("huma-install-desktop-e2e-");
    const makeBundleZip = (name: string, signed: boolean): { bytes: Buffer; sha: string } => {
      const bundleRoot = join(workDir, name);
      const srcApp = join(bundleRoot, "Huma.app");
      mkdirSync(join(srcApp, "Contents", "MacOS"), { recursive: true });
      mkdirSync(join(srcApp, "Contents", "Resources", "bin"), { recursive: true });
      writeFileSync(
        join(srcApp, "Contents", "Info.plist"),
        `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>Huma</string>
  <key>CFBundleIdentifier</key>
  <string>dev.huma.desktop</string>
  <key>CFBundleName</key>
  <string>Huma</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.3.0</string>
  <key>CFBundleVersion</key>
  <string>0.3.0</string>
</dict>
</plist>
`,
        "utf-8",
      );
      const mainBin = join(srcApp, "Contents", "MacOS", "Huma");
      copyFileSync("/usr/bin/true", mainBin);
      chmodSync(mainBin, 0o755);

      const fakeCliPath = join(srcApp, "Contents", "Resources", "bin", "huma");
      writeFileSync(fakeCliPath, "#!/usr/bin/env sh\necho '0.3.0'\n", "utf-8");
      chmodSync(fakeCliPath, 0o755);

      if (signed) {
        const signProc = Bun.spawnSync(
          ["codesign", "--force", "--deep", "--sign", "-", srcApp],
          { stdout: "pipe", stderr: "pipe" },
        );
        expect(signProc.exitCode).toBe(0);
      }

      const zipPath = join(workDir, `${name}.zip`);
      const dittoProc = Bun.spawnSync(
        ["/usr/bin/ditto", "-c", "-k", "--keepParent", srcApp, zipPath],
        { stdout: "pipe", stderr: "pipe" },
      );
      expect(dittoProc.exitCode).toBe(0);
      const bytes = readFileSync(zipPath);
      return { bytes, sha: sha256Hex(bytes) };
    };

    const arch = process.arch === "arm64" ? "arm64" : "x64";
    const assetName = `Huma-darwin-${arch}.zip`;
    const signedBundle = makeBundleZip("signed", true);
    const unsignedBundle = makeBundleZip("unsigned", false);

    let corruptSums = false;
    let serveUnsigned = false;
    const mockServer = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch(req) {
        const path = new URL(req.url).pathname;
        const active = serveUnsigned ? unsignedBundle : signedBundle;
        if (path === "/langchou/huma/releases/latest/download/latest.json") {
          return Response.json({
            schemaVersion: 1,
            version: "0.3.0",
            tag: "v0.3.0",
            recentReleases: [
              { version: "0.3.0", tag: "v0.3.0", notesByLocale: { en: "- New", "zh-CN": "- 新版" } },
              { version: "0.2.7", tag: "v0.2.7", notesByLocale: { en: "- Old", "zh-CN": "- 旧版" } },
            ],
          });
        }
        if (path === "/langchou/huma/releases/download/v0.3.0/SHA256SUMS") {
          const hash = corruptSums ? "0".repeat(64) : active.sha;
          return new Response(`${hash}  ${assetName}\n`, { status: 200 });
        }
        if (path === `/langchou/huma/releases/download/v0.3.0/${assetName}`) {
          return new Response(active.bytes, { status: 200 });
        }
        return new Response("Not Found", { status: 404 });
      },
    });

    try {
      const appDir = join(workDir, "Applications");
      const binDir = join(workDir, "local-bin");
      mkdirSync(join(appDir, "Huma.app", "Contents"), { recursive: true });
      writeFileSync(join(appDir, "Huma.app", "Contents", "Info.plist"), "<plist>v0.2.7</plist>\n");

      const baseEnv: Record<string, string> = {};
      for (const [k, v] of Object.entries(process.env)) {
        if (
          v !== undefined &&
          !/^(?:https?_proxy|all_proxy|no_proxy)$/i.test(k)
        ) {
          baseEnv[k] = v;
        }
      }
      baseEnv.NO_PROXY = "127.0.0.1,localhost";
      baseEnv.HUMA_GITHUB_BASE = `http://127.0.0.1:${mockServer.port}`;
      baseEnv.HUMA_GITHUB_API_BASE = `http://127.0.0.1:${mockServer.port}`;
      baseEnv.HUMA_APP_DIR = appDir;
      baseEnv.HUMA_BIN_DIR = binDir;

      const runInstaller = async (extraEnv: Record<string, string> = {}) => {
        const proc = Bun.spawn(["sh", scriptPath], {
          env: { ...baseEnv, ...extraEnv },
          stdout: "pipe",
          stderr: "pipe",
        });
        const [stdout, stderr, exitCode] = await Promise.all([
          new Response(proc.stdout).text(),
          new Response(proc.stderr).text(),
          proc.exited,
        ]);
        return { exitCode, stdout, stderr };
      };

      // 1. Fail-closed on SHA-256 mismatch (leaves existing v0.2.7 untouched)
      corruptSums = true;
      serveUnsigned = false;
      const failRun = await runInstaller();
      expect(failRun.exitCode).not.toBe(0);
      expect(failRun.stderr).toContain("SHA-256 checksum mismatch");
      expect(readFileSync(join(appDir, "Huma.app", "Contents", "Info.plist"), "utf-8")).toContain(
        "v0.2.7",
      );

      // 2. Fail-closed on unsigned Huma.app (codesign verification)
      corruptSums = false;
      serveUnsigned = true;
      const unsignedRun = await runInstaller();
      expect(unsignedRun.exitCode).not.toBe(0);
      expect(unsignedRun.stderr).toContain("codesign verification failed");
      expect(readFileSync(join(appDir, "Huma.app", "Contents", "Info.plist"), "utf-8")).toContain(
        "v0.2.7",
      );

      // 3. Reject symlinked dest_app before atomic swap
      serveUnsigned = false;
      const symAppDir = join(workDir, "SymApps");
      mkdirSync(symAppDir, { recursive: true });
      symlinkSync(join(workDir, "signed", "Huma.app"), join(symAppDir, "Huma.app"));
      const symAppRun = await runInstaller({ HUMA_APP_DIR: symAppDir });
      expect(symAppRun.exitCode).not.toBe(0);
      expect(symAppRun.stderr).toContain("refusing to replace symlink");

      // 4. Reject symlinked CLI destination (${BIN_DIR}/huma)
      const symBinDir = join(workDir, "SymBin");
      mkdirSync(symBinDir, { recursive: true });
      const sentinel = join(workDir, "sentinel.txt");
      writeFileSync(sentinel, "UNTOUCHED", "utf-8");
      symlinkSync(sentinel, join(symBinDir, "huma"));
      const symBinRun = await runInstaller({ HUMA_BIN_DIR: symBinDir });
      expect(symBinRun.exitCode).not.toBe(0);
      expect(symBinRun.stderr).toContain("refusing to overwrite symlink");
      expect(readFileSync(sentinel, "utf-8")).toBe("UNTOUCHED");

      // 5. Valid signed install resolves v0.3.0, swaps atomically, and syncs CLI
      const okRun = await runInstaller();
      expect(okRun.exitCode).toBe(0);
      expect(okRun.stdout).toContain("Installed Huma.app (v0.3.0)");
      expect(readFileSync(join(appDir, "Huma.app", "Contents", "Info.plist"), "utf-8")).toContain(
        "0.3.0",
      );
      const cliOut = Bun.spawnSync([join(binDir, "huma")], { stdout: "pipe", stderr: "pipe" });
      expect(cliOut.exitCode).toBe(0);
      expect(cliOut.stdout.toString().trim()).toBe("0.3.0");
    } finally {
      mockServer.stop(true);
    }
  });
});

describe("GitHub Actions CI & Release workflow structure", () => {
  test("defines cross-platform desktop builds, recentReleases changelog, draft-then-publish, SLSA attestation, and semver Latest", () => {
    const workflow = readFileSync(join(REPO_ROOT, ".github", "workflows", "release.yml"), "utf-8");
    expect(workflow).toContain("build-cli:");
    expect(workflow).toContain("build-desktop-macos:");
    expect(workflow).toContain("build-desktop-windows:");
    expect(workflow).toContain("build-desktop-linux:");
    expect(workflow).toContain("publish-release:");
    expect(workflow).toContain(
      "needs: [build-cli, build-desktop-macos, build-desktop-windows, build-desktop-linux]",
    );
    expect(workflow).toContain("scripts/build-desktop.ts");
    expect(workflow).toContain("install-desktop.sh");
    expect(workflow).toContain("uninstall.sh");
    expect(workflow).toContain("scripts/uninstall.sh");
    expect(workflow).toContain("Huma-windows-x64-setup.exe");
    expect(workflow).toContain("Huma-linux-x64.AppImage");
    expect(workflow).toContain("Huma-linux-x64.deb");
    expect(workflow).toContain("checksums-macos-app.txt");
    expect(workflow).toContain("--changelog CHANGELOG.md");
    expect(workflow).toContain("actions/upload-artifact@v4");
    expect(workflow).toContain("actions/download-artifact@v4");
    expect(workflow).toContain("scripts/extract-release-notes.ts");
    expect(workflow).toContain("scripts/generate-release-manifest.ts");
    expect(workflow).toContain("scripts/select-latest-tag.ts");
    expect(workflow).toContain("actions/attest-build-provenance@v2");
    expect(workflow).toContain("attestations: write");
    expect(workflow).toContain("id-token: write");
    expect(workflow).toContain("--draft");
    expect(workflow).toContain("--draft=false");
    expect(workflow).toContain("--latest=");
    expect(workflow).toContain("needs: [publish-release]");

    const ciWorkflow = readFileSync(join(REPO_ROOT, ".github", "workflows", "ci.yml"), "utf-8");
    expect(ciWorkflow).toContain("verify-desktop-frontend:");
    expect(ciWorkflow).toContain("verify-desktop-rust:");
    expect(ciWorkflow).toContain("Swatinem/rust-cache@v2");
    expect(ciWorkflow).toContain("cargo check");
    expect(ciWorkflow).toContain("cargo test");
    expect(ciWorkflow).toContain("scripts/install-desktop.sh");
    expect(ciWorkflow).toContain("scripts/uninstall.sh");
  });
});
