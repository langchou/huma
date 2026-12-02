import { afterEach, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildReleaseManifest,
  collectReleaseArtifacts,
  extractNotesByLocale,
  formatSha256Sums,
  generateReleaseManifestFiles,
  normalizeCanonicalTag,
  parseSha256Sums,
  RELEASE_MANIFEST_SCHEMA_VERSION,
  UNIFIED_CHECKSUMS_FILENAME,
  validateRepoSlug,
  verifyLegacyChecksums,
} from "../../../scripts/generate-release-manifest.ts";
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

describe("GitHub Actions release workflow structure", () => {
  test("defines parallel builds, draft-then-publish release, SLSA attestation, and semver Latest", () => {
    const workflow = readFileSync(join(REPO_ROOT, ".github", "workflows", "release.yml"), "utf-8");
    expect(workflow).toContain("build-cli:");
    expect(workflow).toContain("build-macos-app:");
    expect(workflow).toContain("publish-release:");
    expect(workflow).toContain("needs: [build-cli, build-macos-app]");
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
    expect(workflow).toContain("needs: publish-release");
  });
});
