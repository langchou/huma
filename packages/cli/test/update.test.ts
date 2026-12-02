import { afterAll, afterEach, beforeAll, describe, expect, test } from "bun:test";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  createHumaPaths,
  writeDaemonPid,
  writeDaemonState,
} from "@huma/core";
import {
  aggregateReleaseNotesBetween,
  clearScutilProxyCache,
  compareSemver,
  computeSha256,
  configureUpdateI18n,
  createDownloadProgressReporter,
  CURRENT_VERSION,
  detectInstallMethod,
  detectTargetAsset,
  extractLocalizedReleaseNotes,
  extractReleaseHighlights,
  fetchReleaseInfo,
  formatAggregatedReleaseNotesForTerminal,
  formatDownloadProgressLine,
  formatMultiVersionWhatsNewHeader,
  formatReleaseNotesForTerminal,
  formatSelfUpdateOutput,
  getUpdateCheckCachePath,
  maybeNotifyUpdate,
  parseChecksumsFile,
  parseReleaseManifest,
  parseScutilProxyOutput,
  parseSemver,
  performSelfUpdate,
  readUpdateCheckCache,
  readUpdatePreferences,
  resolveProxyForUrl,
  resolveUpdateLocale,
  restartBackgroundServicesAfterUpdate,
  rewriteUrlWithMirror,
  RollingSpeedTracker,
  shouldBypassProxy,
  SOURCE_UPDATE_COMMAND,
  validateMirrorUrl,
  validateProxyUrl,
  validateReleaseUrl,
  validateRepoSlug,
  writeUpdateCheckCache,
} from "../src/update.ts";
import {
  buildCurlArgv,
  downloadBytesResilient,
  fetchSingleHopWithCurl,
  parseCurlHeaderDump,
  resilientFetchWithRedirects,
} from "../src/update-network.ts";

const CLI_ENTRY = resolve(import.meta.dir, "../src/index.ts");
const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

const BILINGUAL_RELEASE_BODY = `<!-- lang:en -->
### Features
- Added \`huma update\` self-updater with **SHA-256** verification
- Added non-intrusive 24h update reminder banner with changelog highlights
- Added bilingual CLI localization (\`en\` and \`zh-CN\`)
- Fourth extra bullet that should be trimmed in 3-bullet banner summaries

\`\`\`sh
- not-a-bullet-inside-code-block
\`\`\`
<!-- /lang:en -->

<!-- lang:zh-CN -->
### 新功能
- 新增 \`huma update\` 自更新命令，支持 **SHA-256** 完整性校验
- 新增无打扰 24 小时新版本提醒横幅，展示核心更新亮点
- 新增中英双语 CLI 界面（\`en\` 与 \`zh-CN\`）
- 第四条更新说明，不会出现在三条摘要横幅中
<!-- /lang:zh-CN -->`;

interface MockServerState {
  latestTag: string;
  latestBody: string;
  latestAssetsMode:
    | "valid"
    | "bad-checksum"
    | "missing-checksum-entry"
    | "empty-binary"
    | "no-checksums"
    | "insecure-asset-url"
    | "redirect-insecure"
    | "redirect-loopback";
  latestHtmlUrl: string | null;
  apiStatus: number;
  apiStatusQueue: number[];
  apiDelayMs: number;
  latestRequestCount: number;
  downloadRequestCount: number;
  binaryPayload: Uint8Array;
  v022Body: string;
}

const { assetName: CURRENT_PLATFORM_ASSET } = detectTargetAsset();

const mockState: MockServerState = {
  latestTag: "v0.3.0",
  latestBody: BILINGUAL_RELEASE_BODY,
  latestAssetsMode: "valid",
  latestHtmlUrl: null,
  apiStatus: 200,
  apiStatusQueue: [],
  apiDelayMs: 0,
  latestRequestCount: 0,
  downloadRequestCount: 0,
  binaryPayload: new TextEncoder().encode("#!/bin/sh\necho 'huma-v0.3.0-mock-binary'\n"),
  v022Body: `<!-- lang:en -->
- Targeted v0.2.2 hotfix release
<!-- /lang:en -->
<!-- lang:zh-CN -->
- 定向 v0.2.2 修复版本
<!-- /lang:zh-CN -->`,
};

let server: ReturnType<typeof Bun.serve>;
let serverBaseUrl = "";

function resetMockState(): void {
  mockState.latestTag = "v0.3.0";
  mockState.latestBody = BILINGUAL_RELEASE_BODY;
  mockState.latestAssetsMode = "valid";
  mockState.latestHtmlUrl = null;
  mockState.apiStatus = 200;
  mockState.apiStatusQueue = [];
  mockState.apiDelayMs = 0;
  mockState.latestRequestCount = 0;
  mockState.downloadRequestCount = 0;
  mockState.binaryPayload = new TextEncoder().encode("#!/bin/sh\necho 'huma-v0.3.0-mock-binary'\n");
}

function buildMockReleaseJson(tag: string, body: string, baseUrl: string) {
  const binaryUrl =
    mockState.latestAssetsMode === "insecure-asset-url"
      ? `http://evil.example/downloads/${tag}/${CURRENT_PLATFORM_ASSET}`
      : `${baseUrl}/downloads/${tag}/${CURRENT_PLATFORM_ASSET}`;

  const assets: Array<{
    name: string;
    browser_download_url: string;
    size: number;
    content_type: string;
  }> = [
    {
      name: CURRENT_PLATFORM_ASSET,
      browser_download_url: binaryUrl,
      size: mockState.binaryPayload.byteLength,
      content_type: "application/octet-stream",
    },
  ];

  if (mockState.latestAssetsMode !== "no-checksums") {
    assets.push({
      name: "checksums.txt",
      browser_download_url: `${baseUrl}/downloads/${tag}/checksums.txt`,
      size: 96,
      content_type: "text/plain",
    });
  }

  return {
    tag_name: tag,
    name: `huma ${tag}`,
    body,
    published_at: "2026-04-15T10:30:00Z",
    html_url: mockState.latestHtmlUrl ?? `https://github.com/langchou/huma/releases/tag/${tag}`,
    prerelease: tag.includes("-"),
    assets,
  };
}

beforeAll(() => {
  server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    async fetch(req) {
      const url = new URL(req.url);
      const path = url.pathname;

      if (path === "/repos/langchou/huma/releases/latest") {
        mockState.latestRequestCount += 1;
        if (mockState.apiDelayMs > 0) {
          await Bun.sleep(mockState.apiDelayMs);
        }
        const statusToReturn =
          mockState.apiStatusQueue.length > 0 ? mockState.apiStatusQueue.shift()! : mockState.apiStatus;
        if (statusToReturn !== 200) {
          return Response.json(
            { message: `Simulated error ${statusToReturn}` },
            { status: statusToReturn },
          );
        }
        return Response.json(
          buildMockReleaseJson(mockState.latestTag, mockState.latestBody, serverBaseUrl),
        );
      }

      if (path === "/repos/langchou/huma/releases/tags/v0.2.2") {
        return Response.json(buildMockReleaseJson("v0.2.2", mockState.v022Body, serverBaseUrl));
      }

      if (path.startsWith("/repos/langchou/huma/releases/tags/")) {
        return Response.json({ message: "Not Found" }, { status: 404 });
      }

      if (path.startsWith("/alt-downloads/")) {
        const fileName = path.slice("/alt-downloads/".length);
        if (fileName === CURRENT_PLATFORM_ASSET) {
          mockState.downloadRequestCount += 1;
          return new Response(mockState.binaryPayload, { status: 200 });
        }
        if (fileName === "checksums.txt") {
          const realHash = computeSha256(mockState.binaryPayload);
          return new Response(`${realHash}  ${CURRENT_PLATFORM_ASSET}\n`, { status: 200 });
        }
      }

      if (path.endsWith(`/${CURRENT_PLATFORM_ASSET}`)) {
        mockState.downloadRequestCount += 1;
        if (mockState.latestAssetsMode === "redirect-insecure") {
          return new Response(null, {
            status: 302,
            headers: { Location: `http://evil.example/${CURRENT_PLATFORM_ASSET}` },
          });
        }
        if (mockState.latestAssetsMode === "redirect-loopback") {
          return new Response(null, {
            status: 302,
            headers: { Location: `/alt-downloads/${CURRENT_PLATFORM_ASSET}` },
          });
        }
        if (mockState.latestAssetsMode === "empty-binary") {
          return new Response(new Uint8Array(0), { status: 200 });
        }
        return new Response(mockState.binaryPayload, {
          status: 200,
          headers: { "Content-Type": "application/octet-stream" },
        });
      }

      if (path.endsWith("/checksums.txt")) {
        const realHash = computeSha256(mockState.binaryPayload);
        if (mockState.latestAssetsMode === "bad-checksum") {
          const fakeHash = "0".repeat(64);
          return new Response(`${fakeHash}  ${CURRENT_PLATFORM_ASSET}\n`, { status: 200 });
        }
        if (mockState.latestAssetsMode === "missing-checksum-entry") {
          return new Response(`${realHash}  huma-other-arch\n`, { status: 200 });
        }
        return new Response(`${realHash}  ${CURRENT_PLATFORM_ASSET}\n`, { status: 200 });
      }

      return new Response("Not Found", { status: 404 });
    },
  });
  serverBaseUrl = `http://127.0.0.1:${server.port}`;
});

afterAll(() => {
  server.stop(true);
});

afterEach(() => {
  resetMockState();
  configureUpdateI18n(null);
  clearScutilProxyCache();
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

async function runHuma(
  args: string[],
  options: {
    humaHome: string;
    harnessHome?: string;
    cwd?: string;
    env?: Record<string, string | undefined>;
  },
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
  const env: Record<string, string | undefined> = {
    ...process.env,
    HUMA_HOME: options.humaHome,
    HUMA_HARNESS_HOME: options.harnessHome ?? options.humaHome,
    HUMA_RELEASES_API_URL: serverBaseUrl,
    NO_COLOR: "1",
    // Isolate from any ambient CI or update-check env vars
    CI: undefined,
    HUMA_NO_UPDATE_CHECK: undefined,
    HUMA_FORCE_UPDATE_CHECK: undefined,
    HUMA_LANG: "en",
    ...options.env,
  };

  // Remove undefined keys so Bun.spawn does not pass literal "undefined"
  const cleanEnv: Record<string, string> = {};
  for (const [k, v] of Object.entries(env)) {
    if (v !== undefined) {
      cleanEnv[k] = v;
    }
  }

  const proc = Bun.spawn(["bun", "run", CLI_ENTRY, ...args], {
    cwd: options.cwd ?? options.humaHome,
    stdout: "pipe",
    stderr: "pipe",
    env: cleanEnv,
  });

  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

describe("compareSemver and semver parsing", () => {
  test("handles leading v, major/minor/patch numeric ordering, and build metadata", () => {
    expect(compareSemver("v0.2.1", "0.2.1")).toBe(0);
    expect(compareSemver("V1.2.3", "v1.2.3")).toBe(0);
    expect(compareSemver("0.2.1", "0.2.2")).toBe(-1);
    expect(compareSemver("0.2.2", "0.2.1")).toBe(1);
    expect(compareSemver("0.2.0", "0.10.0")).toBe(-1);
    expect(compareSemver("0.10.0", "0.2.9")).toBe(1);
    expect(compareSemver("1.0.0", "0.99.99")).toBe(1);
    expect(compareSemver("1.0.0+build.1", "1.0.0+build.2")).toBe(0);
    expect(parseSemver("v1.2.3-rc.1+sha.abc").normalized).toBe("1.2.3-rc.1+sha.abc");
  });

  test("handles SemVer 2.0.0 prerelease precedence rules", () => {
    const ordered = [
      "1.0.0-alpha",
      "1.0.0-alpha.1",
      "1.0.0-alpha.beta",
      "1.0.0-beta",
      "1.0.0-beta.2",
      "1.0.0-beta.11",
      "1.0.0-rc.1",
      "1.0.0",
    ];
    for (let i = 0; i < ordered.length; i += 1) {
      expect(compareSemver(ordered[i]!, ordered[i]!)).toBe(0);
      for (let j = i + 1; j < ordered.length; j += 1) {
        expect(compareSemver(ordered[i]!, ordered[j]!)).toBe(-1);
        expect(compareSemver(ordered[j]!, ordered[i]!)).toBe(1);
      }
    }
    // Numeric identifier always has lower precedence than non-numeric
    expect(compareSemver("1.0.0-1", "1.0.0-alpha")).toBe(-1);
    expect(compareSemver("v0.2.2-rc.1", "v0.2.2")).toBe(-1);
  });

  test("rejects malformed semver strings", () => {
    expect(() => compareSemver("latest", "0.2.1")).toThrow(/Invalid semver/);
    expect(() => compareSemver("0.2", "0.2.1")).toThrow(/Invalid semver/);
    expect(() => compareSemver("v01.2.3", "1.2.3")).toThrow(/Invalid semver/);
    expect(() => compareSemver("", "0.2.1")).toThrow(/Invalid semver/);
  });
});

describe("release notes localization, highlight extraction, and formatting", () => {
  test("extracts bilingual comment blocks for en and zh-CN", () => {
    const enNotes = extractLocalizedReleaseNotes(BILINGUAL_RELEASE_BODY, "en");
    expect(enNotes).toContain("Added `huma update` self-updater");
    expect(enNotes).not.toContain("新增");
    expect(enNotes).not.toContain("<!-- lang:en -->");

    const zhNotes = extractLocalizedReleaseNotes(BILINGUAL_RELEASE_BODY, "zh-CN");
    expect(zhNotes).toContain("新增 `huma update` 自更新命令");
    expect(zhNotes).not.toContain("Added `huma update`");
    expect(zhNotes).not.toContain("<!-- lang:zh-CN -->");
  });

  test("extracts bilingual heading sections and falls back cleanly on monolingual notes", () => {
    const headingBilingual = `## What's New
- English bullet one

## 中文更新说明
- 中文要点一`;

    expect(extractLocalizedReleaseNotes(headingBilingual, "en")).toContain("English bullet one");
    expect(extractLocalizedReleaseNotes(headingBilingual, "en")).not.toContain("中文要点一");
    expect(extractLocalizedReleaseNotes(headingBilingual, "zh-CN")).toContain("中文要点一");
    expect(extractLocalizedReleaseNotes(headingBilingual, "zh-CN")).not.toContain("English bullet one");

    const monolingual = "## Changes\n- Plain single-language release note";
    expect(extractLocalizedReleaseNotes(monolingual, "zh-CN")).toContain("Plain single-language release note");
  });

  test("extracts concise 1-3 highlights per locale while ignoring code blocks", () => {
    const enHighlights = extractReleaseHighlights(BILINGUAL_RELEASE_BODY, 3, "en");
    expect(enHighlights).toHaveLength(3);
    expect(enHighlights[0]).toBe("Added huma update self-updater with SHA-256 verification");
    expect(enHighlights.join("\n")).not.toContain("not-a-bullet-inside-code-block");
    expect(enHighlights.join("\n")).not.toContain("Fourth extra bullet");

    const zhHighlights = extractReleaseHighlights(BILINGUAL_RELEASE_BODY, 2, "zh-CN");
    expect(zhHighlights).toHaveLength(2);
    expect(zhHighlights[0]).toBe("新增 huma update 自更新命令，支持 SHA-256 校验".replace("校验", "完整性校验"));

    const paragraphOnly = "Performance improvements for large session repositories.\nReduced memory footprint.";
    expect(extractReleaseHighlights(paragraphOnly, 2, "en")).toEqual([
      "Performance improvements for large session repositories.",
      "Reduced memory footprint.",
    ]);
  });

  test("formats terminal release notes cleanly for both non-empty and empty bodies", () => {
    const formatted = formatReleaseNotesForTerminal(BILINGUAL_RELEASE_BODY, { locale: "en" });
    expect(formatted).toContain("Features");
    expect(formatted).toContain("huma update");
    expect(formatReleaseNotesForTerminal("", { locale: "zh-CN" })).toContain("此版本未提供更新说明");
  });
});

describe("install method, target asset, checksums, and locale detection", () => {
  test("detects standalone-binary, bun, npm, and source installations", () => {
    expect(
      detectInstallMethod({
        execPath: "/Users/dev/.local/bin/huma",
        argv1: "/$bunfs/root/huma",
        env: {},
      }).method,
    ).toBe("standalone-binary");

    expect(
      detectInstallMethod({
        execPath: "C:\\huma\\huma.exe",
        argv1: "B:/~BUN/root/huma.exe",
        env: {},
      }).method,
    ).toBe("standalone-binary");

    expect(
      detectInstallMethod({
        execPath: "/Users/dev/.bun/bin/bun",
        argv1: "/Users/dev/.bun/install/global/node_modules/huma-git/dist/index.js",
        env: {},
      }).method,
    ).toBe("bun");

    expect(
      detectInstallMethod({
        execPath: "/usr/local/bin/node",
        argv1: "/usr/local/lib/node_modules/huma-git/bin/huma.mjs",
        env: {},
      }).method,
    ).toBe("npm");

    expect(
      detectInstallMethod({
        execPath: "/Users/dev/.bun/bin/bun",
        argv1: "/Users/dev/code/huma/packages/cli/src/index.ts",
        env: {},
      }).method,
    ).toBe("source");

    // Symlink in ~/.bun/bin/huma pointing to node_modules/huma-git/bin/huma.mjs
    const fakeRoot = createTempDir("huma-symlink-detect-");
    const pkgBin = join(fakeRoot, ".bun", "install", "global", "node_modules", "huma-git", "bin", "huma.mjs");
    const shimLink = join(fakeRoot, ".bun", "bin", "huma");
    mkdirSync(join(fakeRoot, ".bun", "install", "global", "node_modules", "huma-git", "bin"), { recursive: true });
    mkdirSync(join(fakeRoot, ".bun", "bin"), { recursive: true });
    writeFileSync(pkgBin, "#!/usr/bin/env node\n");
    symlinkSync(pkgBin, shimLink);
    expect(
      detectInstallMethod({
        execPath: "/Users/dev/.bun/bin/bun",
        argv1: shimLink,
        env: {},
      }).method,
    ).toBe("bun");
  });

  test("detects supported target assets and rejects unsupported platforms", () => {
    expect(detectTargetAsset("darwin", "arm64")).toEqual({
      target: "darwin-arm64",
      assetName: "huma-darwin-arm64",
    });
    expect(detectTargetAsset("darwin", "x64")).toEqual({
      target: "darwin-x64",
      assetName: "huma-darwin-x64",
    });
    expect(detectTargetAsset("linux", "x64")).toEqual({
      target: "linux-x64",
      assetName: "huma-linux-x64",
    });
    expect(detectTargetAsset("linux", "arm64")).toEqual({
      target: "linux-arm64",
      assetName: "huma-linux-arm64",
    });
    expect(() => detectTargetAsset("win32", "x64")).toThrow(/Unsupported operating system/);
    expect(() => detectTargetAsset("linux", "s390x")).toThrow(/Unsupported CPU architecture/);
  });

  test("parses standard sha256sum and shasum checksum formats", () => {
    const h1 = "a".repeat(64);
    const h2 = "b".repeat(64);
    const map = parseChecksumsFile(`# comment\n${h1}  huma-darwin-arm64\n${h2} *./dist/huma-linux-x64\n`);
    expect(map.get("huma-darwin-arm64")).toBe(h1);
    expect(map.get("huma-linux-x64")).toBe(h2);
  });

  test("resolves locale from explicit flag, HUMA_LANG, config.json, system env, and adapter", () => {
    const humaHome = createTempDir("huma-locale-");
    writeFileSync(join(humaHome, "config.json"), JSON.stringify({ language: "zh-CN" }));

    expect(resolveUpdateLocale({ locale: "en", humaHome, env: { HUMA_LANG: "zh-CN" } })).toBe("en");
    expect(resolveUpdateLocale({ humaHome, env: { HUMA_LANG: "zh_CN.UTF-8" } })).toBe("zh-CN");
    expect(resolveUpdateLocale({ humaHome, env: {} })).toBe("zh-CN");
    expect(resolveUpdateLocale({ humaHome: createTempDir("empty-"), env: { LANG: "zh_CN.UTF-8" } })).toBe("zh-CN");
    expect(resolveUpdateLocale({ humaHome: createTempDir("empty-"), env: { LANG: "en_US.UTF-8" } })).toBe("en");

    configureUpdateI18n({ getLocale: () => "zh-CN" });
    expect(resolveUpdateLocale({ humaHome: createTempDir("empty-"), env: {} })).toBe("zh-CN");
  });
});

describe("huma update CLI and self-update engine", () => {
  test("huma update --check displays newer version and bilingual What's New notes (en & zh-CN)", async () => {
    const humaHome = createTempDir("huma-check-");

    const enRes = await runHuma(["update", "--check"], {
      humaHome,
      env: { HUMA_LANG: "en", HUMA_CURRENT_VERSION: "0.2.1" },
    });
    expect(enRes.exitCode).toBe(0);
    expect(enRes.stdout).toContain("Update available: v0.2.1 -> v0.3.0");
    expect(enRes.stdout).toContain("What's New in v0.3.0:");
    expect(enRes.stdout).toContain("SHA-256 verification");
    expect(enRes.stdout).not.toContain("自更新命令");

    const zhRes = await runHuma(["upgrade", "--check"], {
      humaHome,
      env: { HUMA_LANG: "zh-CN", HUMA_CURRENT_VERSION: "0.2.1" },
    });
    expect(zhRes.exitCode).toBe(0);
    expect(zhRes.stdout).toContain("发现新版本：v0.2.1 -> v0.3.0");
    expect(zhRes.stdout).toContain("v0.3.0 更新内容：");
    expect(zhRes.stdout).toContain("自更新命令");
    expect(zhRes.stdout).not.toContain("Added huma update");

    // Specific tag via --version + --json
    const tagRes = await runHuma(["update", "--version", "v0.2.2", "--check", "--json"], {
      humaHome,
      env: { HUMA_LANG: "en", HUMA_CURRENT_VERSION: "0.2.1" },
    });
    expect(tagRes.exitCode).toBe(0);
    const parsed = JSON.parse(tagRes.stdout);
    expect(parsed.tagName).toBe("v0.2.2");
    expect(parsed.targetVersion).toBe("0.2.2");
    expect(parsed.updateAvailable).toBe(true);
    expect(parsed.localizedReleaseNotes).toContain("Targeted v0.2.2 hotfix release");

    // Global option before subcommand + `--version=v0.2.2` syntax + root `--version` still works
    const eqTagRes = await runHuma(["--home", humaHome, "upgrade", "--version=v0.2.2", "--check", "--json"], {
      humaHome,
      env: { HUMA_LANG: "zh-CN", HUMA_CURRENT_VERSION: "0.2.1" },
    });
    expect(eqTagRes.exitCode).toBe(0);
    const parsedEq = JSON.parse(eqTagRes.stdout);
    expect(parsedEq.tagName).toBe("v0.2.2");
    expect(parsedEq.localizedReleaseNotes).toContain("定向 v0.2.2 修复版本");

    const rootVerRes = await runHuma(["--version"], { humaHome });
    expect(rootVerRes.exitCode).toBe(0);
    expect(rootVerRes.stdout.trim()).toBe(CURRENT_VERSION);
  });

  test("supports HUMA_RELEASES_DOWNLOAD_BASE override for asset URLs", async () => {
    const release = await fetchReleaseInfo({
      apiBase: serverBaseUrl,
      downloadBase: `${serverBaseUrl}/alt-downloads`,
    });
    const asset = release.assets.find((a) => a.name === CURRENT_PLATFORM_ASSET);
    expect(asset?.browserDownloadUrl).toBe(`${serverBaseUrl}/alt-downloads/${CURRENT_PLATFORM_ASSET}`);
  });

  test("full standalone binary self-update downloads, verifies SHA-256, atomically replaces binary with 0755, and displays release notes", async () => {
    const humaHome = createTempDir("huma-selfupd-home-");
    const binDir = createTempDir("huma-selfupd-bin-");
    const dummyBinary = join(binDir, "huma");
    const oldContent = "#!/bin/sh\necho 'old-v0.2.1'\n";
    writeFileSync(dummyBinary, oldContent);
    chmodSync(dummyBinary, 0o755);

    // Dry-run first: verifies download & checksum without modifying target binary
    const dryRes = await runHuma(["update", "--dry-run"], {
      humaHome,
      env: {
        HUMA_CURRENT_VERSION: "0.2.1",
        HUMA_INSTALL_METHOD: "standalone-binary",
        HUMA_BINARY_PATH: dummyBinary,
        HUMA_LANG: "en",
      },
    });
    expect(dryRes.exitCode).toBe(0);
    expect(dryRes.stdout).toContain("Dry run: ready to update huma v0.2.1 -> v0.3.0");
    expect(dryRes.stdout).toContain("verified");
    expect(dryRes.stdout).toContain("What's New in v0.3.0:");
    expect(readFileSync(dummyBinary, "utf-8")).toBe(oldContent);

    // Real self-update: atomically replaces binary and preserves 0o755
    const updRes = await runHuma(["update"], {
      humaHome,
      env: {
        HUMA_CURRENT_VERSION: "0.2.1",
        HUMA_INSTALL_METHOD: "standalone-binary",
        HUMA_BINARY_PATH: dummyBinary,
        HUMA_RELEASES_DOWNLOAD_BASE: `${serverBaseUrl}/alt-downloads`,
        HUMA_LANG: "en",
      },
    });
    expect(updRes.exitCode).toBe(0);
    expect(updRes.stdout).toContain("Updated huma: v0.2.1 -> v0.3.0");
    expect(updRes.stdout).toContain("verified");
    expect(updRes.stdout).toContain("What's New in v0.3.0:");
    expect(updRes.stdout).toContain("SHA-256 verification");

    expect(readFileSync(dummyBinary, "utf-8")).toBe(new TextDecoder().decode(mockState.binaryPayload));
    expect(statSync(dummyBinary).mode & 0o777).toBe(0o755);
    // Ensure no leftover .tmp files
    expect(readdirSync(binDir)).toEqual(["huma"]);
  });

  test("rejects SHA-256 checksum mismatch and leaves original binary untouched", async () => {
    const humaHome = createTempDir("huma-badsha-home-");
    const binDir = createTempDir("huma-badsha-bin-");
    const dummyBinary = join(binDir, "huma");
    const originalContent = "#!/bin/sh\necho 'untouched-original'\n";
    writeFileSync(dummyBinary, originalContent);
    chmodSync(dummyBinary, 0o755);

    mockState.latestAssetsMode = "bad-checksum";

    const res = await runHuma(["update"], {
      humaHome,
      env: {
        HUMA_CURRENT_VERSION: "0.2.1",
        HUMA_INSTALL_METHOD: "standalone-binary",
        HUMA_BINARY_PATH: dummyBinary,
      },
    });

    expect(res.exitCode).toBe(1);
    expect(res.stderr).toMatch(/SHA-256 checksum mismatch/i);
    expect(readFileSync(dummyBinary, "utf-8")).toBe(originalContent);
    expect(readdirSync(binDir)).toEqual(["huma"]);
  });

  test("fails closed on missing checksums.txt, empty binary download, or missing checksum entry", async () => {
    const humaHome = createTempDir("huma-failclosed-home-");
    const binDir = createTempDir("huma-failclosed-bin-");
    const dummyBinary = join(binDir, "huma");
    writeFileSync(dummyBinary, "original");
    chmodSync(dummyBinary, 0o755);

    // Missing checksums.txt asset MUST refuse update without touching binary or downloading asset
    mockState.latestAssetsMode = "no-checksums";
    await expect(
      performSelfUpdate({
        humaHome,
        apiBase: serverBaseUrl,
        currentVersion: "0.2.1",
        installMethod: "standalone-binary",
        binaryPath: dummyBinary,
      }),
    ).rejects.toThrow(/checksums\.txt/i);
    expect(mockState.downloadRequestCount).toBe(0);
    expect(readFileSync(dummyBinary, "utf-8")).toBe("original");

    mockState.latestAssetsMode = "empty-binary";
    await expect(
      performSelfUpdate({
        humaHome,
        apiBase: serverBaseUrl,
        currentVersion: "0.2.1",
        installMethod: "standalone-binary",
        binaryPath: dummyBinary,
      }),
    ).rejects.toThrow(/empty/i);
    expect(readFileSync(dummyBinary, "utf-8")).toBe("original");

    mockState.latestAssetsMode = "missing-checksum-entry";
    await expect(
      performSelfUpdate({
        humaHome,
        apiBase: serverBaseUrl,
        currentVersion: "0.2.1",
        installMethod: "standalone-binary",
        binaryPath: dummyBinary,
      }),
    ).rejects.toThrow(/not found in checksums\.txt/i);
    expect(readFileSync(dummyBinary, "utf-8")).toBe("original");
  });

  test("enforces HTTPS URL validation, blocks insecure redirects/downgrades, validates repo/--version, and rejects directory targets", async () => {
    const humaHome = createTempDir("huma-sec-home-");
    const binDir = createTempDir("huma-sec-bin-");
    const dummyBinary = join(binDir, "huma");
    writeFileSync(dummyBinary, "original-binary");
    chmodSync(dummyBinary, 0o755);

    // 1. URL validator allows https and loopback http, rejects remote http / non-http schemes
    expect(validateReleaseUrl("https://api.github.com/repos/langchou/huma", "api").protocol).toBe("https:");
    expect(validateReleaseUrl("http://127.0.0.1:8080/test", "api").hostname).toBe("127.0.0.1");
    expect(validateReleaseUrl("http://localhost:8080/test", "api").hostname).toBe("localhost");
    expect(validateReleaseUrl("http://[::1]:8080/test", "api").protocol).toBe("http:");
    expect(() => validateReleaseUrl("http://api.github.com", "api")).toThrow(/Refusing insecure/);
    expect(() => validateReleaseUrl("file:///etc/passwd", "api")).toThrow(/Refusing insecure/);
    expect(() => validateReleaseUrl("javascript:alert(1)", "api")).toThrow(/Refusing insecure/);

    // 2. Repo slug validator rejects path traversal and malformed inputs before making any request
    expect(validateRepoSlug("langchou/huma")).toBe("langchou/huma");
    expect(validateRepoSlug("my-org/huma.cli_2")).toBe("my-org/huma.cli_2");
    for (const badRepo of ["a/b/../../user", "../evil", "owner/..", "./repo", "owner/repo?x=1", "just-one"]) {
      await expect(
        fetchReleaseInfo({
          apiBase: serverBaseUrl,
          repo: badRepo,
        }),
      ).rejects.toThrow(/Invalid GitHub repository/);
    }
    expect(mockState.latestRequestCount).toBe(0);

    // 3. Invalid --version rejected before making any API request
    for (const badVersion of ["../latest", "latest", "0.2.2; rm -rf /", "0.2"]) {
      await expect(
        fetchReleaseInfo({
          apiBase: serverBaseUrl,
          version: badVersion,
        }),
      ).rejects.toThrow(/Invalid release version/);
    }
    expect(mockState.latestRequestCount).toBe(0);

    // 4. Non-HTTPS apiBase and downloadBase rejected; GITHUB_TOKEN never sent over HTTP
    let fetchCalled = false;
    await expect(
      fetchReleaseInfo({
        apiBase: "http://api.github.com",
        env: { GITHUB_TOKEN: "ghp_secret_must_not_leak" },
        fetchImpl: (async () => {
          fetchCalled = true;
          return new Response("{}");
        }) as unknown as typeof fetch,
      }),
    ).rejects.toThrow(/Refusing insecure/);
    expect(fetchCalled).toBe(false);

    await expect(
      fetchReleaseInfo({
        apiBase: serverBaseUrl,
        downloadBase: "http://evil.example/downloads",
      }),
    ).rejects.toThrow(/Refusing insecure/);

    // 5. Malicious html_url in payload falls back safely to https://github.com/...
    mockState.latestHtmlUrl = "javascript:alert(1)";
    const safeHtmlRelease = await fetchReleaseInfo({ apiBase: serverBaseUrl });
    expect(safeHtmlRelease.htmlUrl).toBe("https://github.com/langchou/huma/releases/tag/v0.3.0");
    mockState.latestHtmlUrl = null;

    // 6. Untrusted non-HTTPS browser_download_url rejected before download
    mockState.latestAssetsMode = "insecure-asset-url";
    await expect(
      performSelfUpdate({
        humaHome,
        apiBase: serverBaseUrl,
        currentVersion: "0.2.1",
        installMethod: "standalone-binary",
        binaryPath: dummyBinary,
      }),
    ).rejects.toThrow(/Refusing insecure asset download URL/);
    expect(readFileSync(dummyBinary, "utf-8")).toBe("original-binary");

    // 7. HTTP 302 redirect to remote non-HTTPS host rejected without contacting remote host
    mockState.latestAssetsMode = "redirect-insecure";
    await expect(
      performSelfUpdate({
        humaHome,
        apiBase: serverBaseUrl,
        currentVersion: "0.2.1",
        installMethod: "standalone-binary",
        binaryPath: dummyBinary,
      }),
    ).rejects.toThrow(/Refusing insecure redirected asset download URL/);
    expect(readFileSync(dummyBinary, "utf-8")).toBe("original-binary");

    // 8. HTTPS -> HTTP protocol downgrade (even to loopback) rejected on both Location and response.url
    await expect(
      fetchReleaseInfo({
        apiBase: "https://api.github.com",
        fetchImpl: (async () =>
          new Response(null, {
            status: 302,
            headers: { Location: "http://127.0.0.1:9999/downgrade" },
          })) as unknown as typeof fetch,
      }),
    ).rejects.toThrow(/Refusing protocol downgrade/);

    await expect(
      fetchReleaseInfo({
        apiBase: "https://api.github.com",
        fetchImpl: (async () => {
          const res = new Response(JSON.stringify({ tag_name: "v0.3.0" }), { status: 200 });
          Object.defineProperty(res, "url", { value: "http://127.0.0.1:9999/downgraded" });
          return res;
        }) as unknown as typeof fetch,
      }),
    ).rejects.toThrow(/Refusing protocol downgrade/);

    // 9. Safe loopback redirect succeeds end-to-end
    mockState.latestAssetsMode = "redirect-loopback";
    const redirOk = await performSelfUpdate({
      humaHome,
      apiBase: serverBaseUrl,
      currentVersion: "0.2.1",
      installMethod: "standalone-binary",
      binaryPath: dummyBinary,
    });
    expect(redirOk.updated).toBe(true);
    expect(redirOk.checksumVerified).toBe(true);
    expect(readFileSync(dummyBinary, "utf-8")).toBe(new TextDecoder().decode(mockState.binaryPayload));

    // 10. Directory target path fails cleanly BEFORE downloading any assets
    mockState.latestAssetsMode = "valid";
    mockState.downloadRequestCount = 0;
    await expect(
      performSelfUpdate({
        humaHome,
        apiBase: serverBaseUrl,
        currentVersion: "0.2.1",
        installMethod: "standalone-binary",
        binaryPath: binDir,
      }),
    ).rejects.toThrow(/not a regular file/i);
    expect(mockState.downloadRequestCount).toBe(0);
  });

  test("skips reinstall when already up to date and reinstalls when --force is passed", async () => {
    const humaHome = createTempDir("huma-uptodate-home-");
    const binDir = createTempDir("huma-uptodate-bin-");
    const dummyBinary = join(binDir, "huma");
    writeFileSync(dummyBinary, "existing-v0.3.0");
    chmodSync(dummyBinary, 0o755);

    const noForceRes = await runHuma(["update"], {
      humaHome,
      env: {
        HUMA_CURRENT_VERSION: "0.3.0",
        HUMA_INSTALL_METHOD: "standalone-binary",
        HUMA_BINARY_PATH: dummyBinary,
      },
    });
    expect(noForceRes.exitCode).toBe(0);
    expect(noForceRes.stdout).toContain("Already up to date: huma v0.3.0");
    expect(noForceRes.stdout).toContain("--force");
    expect(mockState.downloadRequestCount).toBe(0);
    expect(readFileSync(dummyBinary, "utf-8")).toBe("existing-v0.3.0");

    const forceRes = await runHuma(["update", "--force"], {
      humaHome,
      env: {
        HUMA_CURRENT_VERSION: "0.3.0",
        HUMA_INSTALL_METHOD: "standalone-binary",
        HUMA_BINARY_PATH: dummyBinary,
      },
    });
    expect(forceRes.exitCode).toBe(0);
    expect(forceRes.stdout).toContain("Updated huma: v0.3.0 -> v0.3.0");
    expect(forceRes.stdout).toContain("What's New in v0.3.0:");
    expect(mockState.downloadRequestCount).toBe(1);
    expect(readFileSync(dummyBinary, "utf-8")).toBe(new TextDecoder().decode(mockState.binaryPayload));
  });

  test("handles npm, bun, and source install methods cleanly", async () => {
    const humaHome = createTempDir("huma-methods-");

    // Source install returns clear manual instructions
    const sourceResult = await performSelfUpdate({
      humaHome,
      apiBase: serverBaseUrl,
      currentVersion: "0.2.1",
      installMethod: "source",
      binaryPath: "/repo/packages/cli/src/index.ts",
    });
    expect(sourceResult.status).toBe("manual-required");
    expect(sourceResult.updated).toBe(false);
    expect(sourceResult.command).toBe(SOURCE_UPDATE_COMMAND);

    // bun dry-run returns exact command without spawning
    let spawned = false;
    const bunDry = await performSelfUpdate({
      humaHome,
      apiBase: serverBaseUrl,
      currentVersion: "0.2.1",
      installMethod: "bun",
      dryRun: true,
      spawnImpl: () => {
        spawned = true;
        return { exitCode: 0 };
      },
    });
    expect(bunDry.status).toBe("dry-run");
    expect(bunDry.command).toBe("bun install -g huma-git@0.3.0");
    expect(spawned).toBe(false);

    // npm execution invokes npm install -g huma-git@0.3.0
    let executedCmd: string[] = [];
    const npmExec = await performSelfUpdate({
      humaHome,
      apiBase: serverBaseUrl,
      currentVersion: "0.2.1",
      installMethod: "npm",
      spawnImpl: (cmd) => {
        executedCmd = cmd;
        return { exitCode: 0 };
      },
    });
    expect(npmExec.status).toBe("updated");
    expect(npmExec.updated).toBe(true);
    expect(executedCmd).toEqual(["npm", "install", "-g", "huma-git@0.3.0"]);
  });
});

describe("non-intrusive cached update reminder notifier", () => {
  test("populates 24h cache, prints bilingual highlights on stderr, and avoids repeat network calls within TTL", async () => {
    const humaHome = createTempDir("huma-notify-home-");
    const bizDir = createTempDir("huma-notify-cwd-");

    // Initialize huma silently first (with update check disabled)
    const initRes = await runHuma(["init", "--device-id", "notify-dev", "--json"], {
      humaHome,
      cwd: bizDir,
    });
    expect(initRes.exitCode).toBe(0);
    expect(mockState.latestRequestCount).toBe(0);

    // 1. First status command with TTY forced -> fetches once, writes cache, prints EN banner on stderr
    const st1 = await runHuma(["status"], {
      humaHome,
      cwd: bizDir,
      env: {
        HUMA_CURRENT_VERSION: "0.2.1",
        HUMA_FORCE_UPDATE_CHECK: "1",
        HUMA_LANG: "en",
      },
    });
    expect(st1.exitCode).toBe(0);
    expect(st1.stdout).toContain("huma");
    expect(st1.stdout).not.toContain("Update available:");
    expect(st1.stderr).toContain("Update available: v0.2.1 -> v0.3.0");
    expect(st1.stderr).toContain("Added huma update self-updater with SHA-256 verification");
    expect(st1.stderr).toContain('Run "huma update" to upgrade');
    expect(mockState.latestRequestCount).toBe(1);

    // Verify cache file schema
    const cachePath = getUpdateCheckCachePath(humaHome);
    expect(existsSync(cachePath)).toBe(true);
    const cache = readUpdateCheckCache(humaHome);
    expect(cache).not.toBeNull();
    expect(cache!.latestVersion).toBe("0.3.0");
    expect(cache!.tagName).toBe("v0.3.0");
    expect(cache!.releaseUrl).toContain("/releases/tag/v0.3.0");
    expect(cache!.releaseNotes).toContain("<!-- lang:zh-CN -->");
    expect(cache!.highlights.length).toBe(3);
    expect(cache!.publishedAt).toBe("2026-04-15T10:30:00Z");

    // 2. Second status command within 24h TTL switched to zh-CN -> ZERO network calls, renders Chinese highlights!
    const st2 = await runHuma(["status"], {
      humaHome,
      cwd: bizDir,
      env: {
        HUMA_CURRENT_VERSION: "0.2.1",
        HUMA_FORCE_UPDATE_CHECK: "1",
        HUMA_LANG: "zh-CN",
      },
    });
    expect(st2.exitCode).toBe(0);
    expect(mockState.latestRequestCount).toBe(1); // Still 1! Served synchronously from cache!
    expect(st2.stderr).toContain("发现新版本：v0.2.1 -> v0.3.0");
    expect(st2.stderr).toContain("新增 huma update 自更新命令");
    expect(st2.stderr).toContain('运行 "huma update" 更新');

    // 3. Suppressed when --json is passed
    const stJson = await runHuma(["status", "--json"], {
      humaHome,
      cwd: bizDir,
      env: {
        HUMA_CURRENT_VERSION: "0.2.1",
        HUMA_FORCE_UPDATE_CHECK: "1",
      },
    });
    expect(stJson.exitCode).toBe(0);
    expect(() => JSON.parse(stJson.stdout)).not.toThrow();
    expect(stJson.stderr).toBe("");

    // 4. Suppressed when HUMA_NO_UPDATE_CHECK=1
    const stMuted = await runHuma(["status"], {
      humaHome,
      cwd: bizDir,
      env: {
        HUMA_CURRENT_VERSION: "0.2.1",
        HUMA_FORCE_UPDATE_CHECK: "1",
        HUMA_NO_UPDATE_CHECK: "1",
      },
    });
    expect(stMuted.exitCode).toBe(0);
    expect(stMuted.stderr).toBe("");

    // 5. Suppressed when CI=true
    const stCi = await runHuma(["status"], {
      humaHome,
      cwd: bizDir,
      env: {
        HUMA_CURRENT_VERSION: "0.2.1",
        HUMA_FORCE_UPDATE_CHECK: "1",
        CI: "true",
      },
    });
    expect(stCi.exitCode).toBe(0);
    expect(stCi.stderr).toBe("");

    // 6. Suppressed on non-TTY by default (piped stderr without HUMA_FORCE_UPDATE_CHECK)
    const stNonTty = await runHuma(["status"], {
      humaHome,
      cwd: bizDir,
      env: {
        HUMA_CURRENT_VERSION: "0.2.1",
      },
    });
    expect(stNonTty.exitCode).toBe(0);
    expect(stNonTty.stderr).toBe("");
  });

  test("refreshes stale cache past 24h TTL and skips update/upgrade/daemon _run commands", async () => {
    const humaHome = createTempDir("huma-stale-");
    const staleDate = new Date(Date.now() - 25 * 60 * 60 * 1000).toISOString();
    writeUpdateCheckCache(
      {
        checkedAt: staleDate,
        latestVersion: "0.2.2",
        tagName: "v0.2.2",
        releaseUrl: "https://github.com/langchou/huma/releases/tag/v0.2.2",
        releaseNotes: "- Old cached note",
        highlights: ["Old cached note"],
        publishedAt: null,
      },
      humaHome,
    );

    const skippedUpdate = await maybeNotifyUpdate({
      humaHome,
      commandName: "update",
      isTTY: true,
      apiBase: serverBaseUrl,
      currentVersion: "0.2.1",
      env: {},
    });
    expect(skippedUpdate.notified).toBe(false);
    expect(skippedUpdate.skippedReason).toBe("command");

    const skippedDaemon = await maybeNotifyUpdate({
      humaHome,
      commandName: "daemon _run",
      isTTY: true,
      apiBase: serverBaseUrl,
      currentVersion: "0.2.1",
      env: {},
    });
    expect(skippedDaemon.notified).toBe(false);
    expect(skippedDaemon.skippedReason).toBe("command");
    expect(mockState.latestRequestCount).toBe(0);

    let stderrOut = "";
    const refreshed = await maybeNotifyUpdate({
      humaHome,
      commandName: "status",
      isTTY: true,
      apiBase: serverBaseUrl,
      currentVersion: "0.2.1",
      locale: "en",
      env: {},
      writeStderr: (chunk) => {
        stderrOut += chunk;
      },
    });
    expect(refreshed.notified).toBe(true);
    expect(refreshed.refreshed).toBe(true);
    expect(refreshed.cache?.latestVersion).toBe("0.3.0");
    expect(mockState.latestRequestCount).toBe(1);
    expect(stderrOut).toContain("v0.2.1 -> v0.3.0");
  });

  test("is completely resilient to HTTP 500, offline errors, and timeouts without failing CLI commands", async () => {
    const humaHome = createTempDir("huma-offline-home-");
    const bizDir = createTempDir("huma-offline-cwd-");

    await runHuma(["init", "--device-id", "offline-dev", "--json"], { humaHome, cwd: bizDir });

    // HTTP 500 from API
    mockState.apiStatus = 500;
    const res500 = await runHuma(["status"], {
      humaHome,
      cwd: bizDir,
      env: {
        HUMA_CURRENT_VERSION: "0.2.1",
        HUMA_FORCE_UPDATE_CHECK: "1",
      },
    });
    expect(res500.exitCode).toBe(0);
    expect(res500.stderr).toBe("");

    // Timeout resilience via direct maybeNotifyUpdate
    mockState.apiStatus = 200;
    mockState.apiDelayMs = 400;
    let stderrCaptured = "";
    const timedOut = await maybeNotifyUpdate({
      humaHome: createTempDir("huma-timeout-"),
      commandName: "status",
      isTTY: true,
      apiBase: serverBaseUrl,
      currentVersion: "0.2.1",
      timeoutMs: 50,
      env: {},
      writeStderr: (text) => {
        stderrCaptured += text;
      },
    });
    expect(timedOut.notified).toBe(false);
    expect(timedOut.skippedReason).toBe("fetch-failed");
    expect(stderrCaptured).toBe("");

    // Unreachable endpoint resilience
    const offline = await maybeNotifyUpdate({
      humaHome: createTempDir("huma-unreach-"),
      commandName: "status",
      isTTY: true,
      apiBase: "http://127.0.0.1:1",
      currentVersion: "0.2.1",
      timeoutMs: 300,
      env: {},
      writeStderr: (text) => {
        stderrCaptured += text;
      },
    });
    expect(offline.notified).toBe(false);
    expect(offline.skippedReason).toBe("fetch-failed");
    expect(stderrCaptured).toBe("");
  });

  test("integrates --lang flag and persisted config.language across huma update and reminder banner", async () => {
    const humaHome = createTempDir("huma-i18n-update-home-");
    const bizDir = createTempDir("huma-i18n-update-cwd-");

    // Initialize and persist zh-CN language via `huma lang zh-CN`
    const initRes = await runHuma(["init", "--device-id", "i18n-upd-dev", "--json"], {
      humaHome,
      cwd: bizDir,
    });
    expect(initRes.exitCode).toBe(0);

    const setLangRes = await runHuma(["lang", "zh-CN"], {
      humaHome,
      cwd: bizDir,
      env: { HUMA_LANG: undefined, LANG: "en_US.UTF-8" },
    });
    expect(setLangRes.exitCode).toBe(0);

    // `huma update --check` picks up persisted `config.language: "zh-CN"` without HUMA_LANG
    const cfgCheck = await runHuma(["update", "--check"], {
      humaHome,
      cwd: bizDir,
      env: {
        HUMA_LANG: undefined,
        LANG: "en_US.UTF-8",
        HUMA_CURRENT_VERSION: "0.2.1",
      },
    });
    expect(cfgCheck.exitCode).toBe(0);
    expect(cfgCheck.stdout).toContain("发现新版本：v0.2.1 -> v0.3.0");
    expect(cfgCheck.stdout).toContain("自更新命令");

    // `--lang en` overrides persisted `config.language: "zh-CN"` for both `huma update` and banner
    const flagCheck = await runHuma(["--lang", "en", "update", "--check"], {
      humaHome,
      cwd: bizDir,
      env: {
        HUMA_LANG: undefined,
        LANG: "zh_CN.UTF-8",
        HUMA_CURRENT_VERSION: "0.2.1",
      },
    });
    expect(flagCheck.exitCode).toBe(0);
    expect(flagCheck.stdout).toContain("Update available: v0.2.1 -> v0.3.0");
    expect(flagCheck.stdout).toContain("SHA-256 verification");

    // `postAction` update reminder banner respects `--lang zh-CN` overriding `HUMA_LANG=en`
    const bannerZh = await runHuma(["--lang", "zh-CN", "status"], {
      humaHome,
      cwd: bizDir,
      env: {
        HUMA_LANG: "en",
        HUMA_CURRENT_VERSION: "0.2.1",
        HUMA_FORCE_UPDATE_CHECK: "1",
      },
    });
    expect(bannerZh.exitCode).toBe(0);
    expect(bannerZh.stdout).toContain("当前分支");
    expect(bannerZh.stderr).toContain("发现新版本：v0.2.1 -> v0.3.0");
    expect(bannerZh.stderr).toContain("新增 huma update 自更新命令");
  });

  test("RC-5: automatically restarts a running huma daemon with preserved flags after binary self-update", async () => {
    const humaHome = createTempDir("huma-upd-restart-home-");
    const paths = createHumaPaths(humaHome);

    // Spawn a real dummy sleep child process to stand in for a running stale daemon PID
    const dummy = Bun.spawn(["sleep", "30"], { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
    try {
      writeDaemonPid(paths, dummy.pid);
      writeDaemonState(paths, {
        status: "running",
        pid: dummy.pid,
        startedAt: "2026-12-01T10:00:00.000Z",
        stoppedAt: null,
        intervalMs: 45_000,
        remoteName: "origin",
        autoPush: true,
        totalTicks: 5,
        totalCommits: 2,
        totalSyncs: 1,
        lastTickAt: "2026-12-01T10:05:00.000Z",
        lastSync: null,
        lastError: null,
        phase: "idle",
        paused: false,
        idleSeconds: 90,
        pendingUpload: false,
        pendingUploadCommits: 0,
        lastActivityAt: null,
        lastUploadAt: null,
        trackedSessionsCount: 3,
        lastSyncNowNonce: null,
      });

      const spawnedCmds: string[][] = [];
      const restartRes = await restartBackgroundServicesAfterUpdate({
        humaHome,
        executablePath: "/usr/local/bin/huma",
        installMethod: "standalone-binary",
        spawnCommand: (cmd) => {
          spawnedCmds.push(cmd);
          return { exitCode: 0, stdout: "started", stderr: "" };
        },
      });

      expect(restartRes.restartedDaemon).toBe(true);
      expect(restartRes.restartError).toBeUndefined();
      expect(spawnedCmds).toHaveLength(1);
      expect(spawnedCmds[0]).toEqual([
        "/usr/local/bin/huma",
        "--home",
        humaHome,
        "daemon",
        "start",
        "--interval-ms",
        "45000",
        "--idle-seconds",
        "90",
        "--remote",
        "origin",
      ]);

      // Verify performSelfUpdate invokes restartServicesImpl on real binary replacement
      const binDir = createTempDir("huma-upd-restart-bin-");
      const targetBin = join(binDir, "huma");
      writeFileSync(targetBin, "old-v0.2.2-binary");
      chmodSync(targetBin, 0o755);

      let restartHookCalledWith = "";
      const updRes = await performSelfUpdate({
        apiBase: serverBaseUrl,
        downloadBase: serverBaseUrl,
        currentVersion: "0.2.2",
        installMethod: "standalone-binary",
        binaryPath: targetBin,
        humaHome,
        restartServices: true,
        restartServicesImpl: async ({ executablePath }) => {
          restartHookCalledWith = executablePath;
          return { restartedDaemon: true };
        },
      });

      expect(updRes.status).toBe("updated");
      expect(updRes.restartedDaemon).toBe(true);
      expect(restartHookCalledWith).toBe(realpathSync(targetBin));
    } finally {
      try {
        dummy.kill();
      } catch {
        // already stopped by stopDaemonProcess
      }
    }
  });
});

describe("update network resilience: proxy discovery, retries, and curl fallback", () => {
  const SAMPLE_SCUTIL_OUTPUT = `<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
    1 : 192.168.0.0/16
    2 : 10.0.0.0/8
    3 : 172.16.0.0/12
    4 : localhost
    5 : *.local
    6 : *.crashlytics.com
    7 : <local>
  }
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7890
  HTTPSProxy : 127.0.0.1
  ProxyAutoConfigEnable : 0
  ProxyAutoDiscoveryEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 7891
  SOCKSProxy : 127.0.0.1
}`;

  test("parseScutilProxyOutput parses HTTPS, HTTP, SOCKS, ExceptionsList, nested blocks, and disabled entries", () => {
    const parsed = parseScutilProxyOutput(SAMPLE_SCUTIL_OUTPUT);
    expect(parsed.httpEnable).toBe(true);
    expect(parsed.httpProxy).toBe("127.0.0.1");
    expect(parsed.httpPort).toBe(7890);
    expect(parsed.httpsEnable).toBe(true);
    expect(parsed.httpsProxy).toBe("127.0.0.1");
    expect(parsed.httpsPort).toBe(7890);
    expect(parsed.socksEnable).toBe(true);
    expect(parsed.socksProxy).toBe("127.0.0.1");
    expect(parsed.socksPort).toBe(7891);
    expect(parsed.exceptionsList).toEqual([
      "127.0.0.1",
      "192.168.0.0/16",
      "10.0.0.0/8",
      "172.16.0.0/12",
      "localhost",
      "*.local",
      "*.crashlytics.com",
      "<local>",
    ]);

    // Disabled entries with stale host/port values + unrelated nested dictionary must be respected
    const disabledOutput = `<dictionary> {
  ExceptionsList : <array> {
  }
  __SCOPED__ : <dictionary> {
    en0 : <dictionary> {
      HTTPSEnable : 1
      HTTPSProxy : 10.9.9.9
      HTTPSPort : 8888
    }
  }
  HTTPEnable : 0
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 0
  HTTPSPort : 0
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 0
  SOCKSPort : 99999
  SOCKSProxy : 127.0.0.1
}`;
    const disabled = parseScutilProxyOutput(disabledOutput);
    expect(disabled.httpEnable).toBe(false);
    expect(disabled.httpsEnable).toBe(false);
    expect(disabled.httpsPort).toBeUndefined();
    expect(disabled.socksEnable).toBe(false);
    expect(disabled.socksPort).toBeUndefined();
    expect(disabled.exceptionsList).toEqual([]);
    expect(
      resolveProxyForUrl("https://api.github.com/repos/langchou/huma/releases/latest", {
        env: {},
        platform: "darwin",
        scutilConfig: disabled,
      }),
    ).toBeNull();

    // SOCKS-only scutil config resolves to socks5h://
    const socksOnly = parseScutilProxyOutput(`<dictionary> {
  HTTPEnable : 0
  HTTPSEnable : 0
  SOCKSEnable : 1
  SOCKSProxy : 127.0.0.1
  SOCKSPort : 1080
}`);
    expect(
      resolveProxyForUrl("https://api.github.com/repos/langchou/huma/releases/latest", {
        env: {},
        platform: "darwin",
        scutilConfig: socksOnly,
      }),
    ).toEqual({
      url: "socks5h://127.0.0.1:1080",
      protocol: "socks5h:",
      source: "macos-scutil",
    });
  });

  test("shouldBypassProxy handles loopback, NO_PROXY, *.local, .domain, IPv4 CIDR, and <local>", () => {
    // Loopback is ALWAYS bypassed regardless of NO_PROXY or proxy env
    for (const loopbackUrl of [
      "http://127.0.0.1:8080/api",
      "http://127.0.1.5:3000/api",
      "http://localhost:9000/api",
      "http://sub.localhost:9000/api",
      "http://[::1]:8080/api",
      "https://[::1]/api",
    ]) {
      expect(shouldBypassProxy(loopbackUrl, { env: {} })).toBe(true);
      expect(
        resolveProxyForUrl(loopbackUrl, {
          env: {
            HTTP_PROXY: "http://127.0.0.1:7890",
            HTTPS_PROXY: "http://127.0.0.1:7890",
            ALL_PROXY: "socks5://127.0.0.1:7890",
          },
        }),
      ).toBeNull();
    }

    // NO_PROXY exact host, .domain, *.local, port-scoped, CIDR, and wildcard
    const noProxyEnv = {
      NO_PROXY: "exact.example.com, .corp.example, *.local, port.example:8443, 192.168.0.0/16, 172.16.0.0/12",
    };
    expect(shouldBypassProxy("https://exact.example.com/v1", { env: noProxyEnv })).toBe(true);
    expect(shouldBypassProxy("https://sub.exact.example.com/v1", { env: noProxyEnv })).toBe(false);
    expect(shouldBypassProxy("https://corp.example/v1", { env: noProxyEnv })).toBe(true);
    expect(shouldBypassProxy("https://api.corp.example/v1", { env: noProxyEnv })).toBe(true);
    expect(shouldBypassProxy("https://notcorp.example/v1", { env: noProxyEnv })).toBe(false);
    expect(shouldBypassProxy("http://printer.local/status", { env: noProxyEnv })).toBe(true);
    expect(shouldBypassProxy("http://a.b.local/status", { env: noProxyEnv })).toBe(true);
    expect(shouldBypassProxy("http://local/status", { env: noProxyEnv })).toBe(false);
    expect(shouldBypassProxy("https://port.example:8443/v1", { env: noProxyEnv })).toBe(true);
    expect(shouldBypassProxy("https://port.example/v1", { env: noProxyEnv })).toBe(false);
    expect(shouldBypassProxy("http://192.168.10.25/test", { env: noProxyEnv })).toBe(true);
    expect(shouldBypassProxy("http://192.169.0.1/test", { env: noProxyEnv })).toBe(false);
    expect(shouldBypassProxy("http://172.16.0.1/test", { env: noProxyEnv })).toBe(true);
    expect(shouldBypassProxy("http://172.31.255.255/test", { env: noProxyEnv })).toBe(true);
    expect(shouldBypassProxy("http://172.32.0.1/test", { env: noProxyEnv })).toBe(false);
    expect(shouldBypassProxy("https://api.github.com/repos/langchou/huma", { env: noProxyEnv })).toBe(false);
    expect(shouldBypassProxy("https://api.github.com/repos/langchou/huma", { env: { no_proxy: "*" } })).toBe(true);

    // <local> matches unqualified hostnames without dots and excludes FQDNs / IPs
    expect(shouldBypassProxy("http://intranet/releases", { env: {}, exceptionsList: ["<local>"] })).toBe(true);
    expect(shouldBypassProxy("https://myserver:8443/api", { env: {}, exceptionsList: ["<local>"] })).toBe(true);
    expect(shouldBypassProxy("https://api.github.com/api", { env: {}, exceptionsList: ["<local>"] })).toBe(false);
    expect(shouldBypassProxy("http://192.168.1.1/api", { env: {}, exceptionsList: ["<local>"] })).toBe(false);
  });

  test("resolveProxyForUrl prioritizes explicit env, falls back to macOS scutil, and validates proxy URLs", () => {
    const scutil = parseScutilProxyOutput(SAMPLE_SCUTIL_OUTPUT);

    // 1. Explicit env wins over macOS scutil
    expect(
      resolveProxyForUrl("https://api.github.com/repos/langchou/huma/releases/latest", {
        env: { HTTPS_PROXY: "http://127.0.0.1:8888" },
        platform: "darwin",
        scutilConfig: scutil,
      }),
    ).toEqual({
      url: "http://127.0.0.1:8888",
      protocol: "http:",
      source: "env",
    });

    // 2. Falls back to macOS scutil when env has no proxy
    expect(
      resolveProxyForUrl("https://api.github.com/repos/langchou/huma/releases/latest", {
        env: {},
        platform: "darwin",
        scutilConfig: scutil,
      }),
    ).toEqual({
      url: "http://127.0.0.1:7890",
      protocol: "http:",
      source: "macos-scutil",
    });

    // 3. Respects scutil ExceptionsList (e.g., *.crashlytics.com, 192.168.0.0/16, <local>)
    expect(
      resolveProxyForUrl("https://reports.crashlytics.com/v1", {
        env: {},
        platform: "darwin",
        scutilConfig: scutil,
      }),
    ).toBeNull();
    expect(
      resolveProxyForUrl("http://192.168.1.10/asset", {
        env: {},
        platform: "darwin",
        scutilConfig: scutil,
      }),
    ).toBeNull();
    expect(
      resolveProxyForUrl("http://intranet/asset", {
        env: {},
        platform: "darwin",
        scutilConfig: scutil,
      }),
    ).toBeNull();

    // 4. Non-darwin platforms do not query macOS system proxy even on a macOS host with scutil active
    expect(
      resolveProxyForUrl("https://api.github.com/repos/langchou/huma/releases/latest", {
        env: {},
        platform: "linux",
      }),
    ).toBeNull();

    // 5. Proxy URL validation allows http/https/socks* and rejects bad schemes / control chars
    expect(validateProxyUrl("http://127.0.0.1:7890")).toBe("http://127.0.0.1:7890");
    expect(validateProxyUrl("https://proxy.example.com:8443")).toBe("https://proxy.example.com:8443");
    expect(validateProxyUrl("socks4://127.0.0.1:1080")).toBe("socks4://127.0.0.1:1080");
    expect(validateProxyUrl("socks4a://127.0.0.1:1080")).toBe("socks4a://127.0.0.1:1080");
    expect(validateProxyUrl("socks5://127.0.0.1:1080")).toBe("socks5://127.0.0.1:1080");
    expect(validateProxyUrl("socks5h://127.0.0.1:1080")).toBe("socks5h://127.0.0.1:1080");
    expect(validateProxyUrl("127.0.0.1:7890")).toBe("http://127.0.0.1:7890");
    expect(validateProxyUrl("file:///etc/passwd")).toBeNull();
    expect(validateProxyUrl("ftp://127.0.0.1:21")).toBeNull();
    expect(validateProxyUrl("javascript:alert(1)")).toBeNull();
    expect(validateProxyUrl("http://127.0.0.1:7890\r\nX-Injected: 1")).toBeNull();
    expect(validateProxyUrl("http://127.0.0.1:7890 --evil")).toBeNull();
  });

  test("retries transient ECONNRESET and HTTP 503/502 errors, skips retries on fast checks, and appends bilingual hints", async () => {
    // 1. Transient ECONNRESET on mock fetchImpl succeeds on attempt 3 (without hijacking fetchImpl!)
    let econnresetAttempts = 0;
    const econnresetRelease = await fetchReleaseInfo({
      apiBase: "https://api.github.com",
      timeoutMs: 5_000,
      env: {},
      fetchImpl: (async () => {
        econnresetAttempts += 1;
        if (econnresetAttempts < 3) {
          const err = new Error("The socket connection was closed unexpectedly") as Error & { code?: string };
          err.code = "ECONNRESET";
          throw err;
        }
        return Response.json(buildMockReleaseJson("v0.3.0", BILINGUAL_RELEASE_BODY, "https://api.github.com"));
      }) as unknown as typeof fetch,
    });
    expect(econnresetAttempts).toBe(3);
    expect(econnresetRelease.tagName).toBe("v0.3.0");

    // 2. Hermetic local server returning HTTP 503 then 502 then 200 succeeds on attempt 3
    mockState.apiStatusQueue = [503, 502];
    const retry503Release = await fetchReleaseInfo({
      apiBase: serverBaseUrl,
      timeoutMs: 5_000,
      env: {},
    });
    expect(retry503Release.tagName).toBe("v0.3.0");
    expect(mockState.latestRequestCount).toBe(3);

    // 3. Fast startup notify check (timeoutMs <= 2500) performs 0 retries so startup stays instant
    let fastAttempts = 0;
    await expect(
      fetchReleaseInfo({
        apiBase: "https://api.github.com",
        timeoutMs: 1_500,
        locale: "en",
        env: {},
        fetchImpl: (async () => {
          fastAttempts += 1;
          const err = new Error("read ECONNRESET") as Error & { code?: string };
          err.code = "ECONNRESET";
          throw err;
        }) as unknown as typeof fetch,
      }),
    ).rejects.toThrow(/HTTPS_PROXY/);
    expect(fastAttempts).toBe(1);

    // 4. Caller-supplied fetchImpl mock is NEVER hijacked by curl fallback even on loopback URLs,
    //    and localized bilingual network error hints appear for both en and zh-CN
    let mockAttempts = 0;
    let enErrMsg = "";
    try {
      await fetchReleaseInfo({
        apiBase: serverBaseUrl,
        timeoutMs: 1_500,
        locale: "en",
        env: {},
        fetchImpl: (async () => {
          mockAttempts += 1;
          throw new Error("ECONNRESET simulated");
        }) as unknown as typeof fetch,
      });
    } catch (err) {
      enErrMsg = err instanceof Error ? err.message : String(err);
    }
    expect(mockAttempts).toBe(1);
    expect(enErrMsg).toContain("ECONNRESET simulated");
    expect(enErrMsg).toContain("HTTPS_PROXY");
    expect(enErrMsg).toContain("Check your network connection");

    let zhErrMsg = "";
    try {
      await fetchReleaseInfo({
        apiBase: serverBaseUrl,
        timeoutMs: 1_500,
        locale: "zh-CN",
        env: {},
        fetchImpl: (async () => {
          throw new Error("ECONNRESET simulated");
        }) as unknown as typeof fetch,
      });
    } catch (err) {
      zhErrMsg = err instanceof Error ? err.message : String(err);
    }
    expect(zhErrMsg).toContain("HTTPS_PROXY");
    expect(zhErrMsg).toContain("请检查网络连接");
  });

  test("curl fallback enforces security invariants, handles binary downloads, rejects downgrades, and strips cross-origin Authorization", async () => {
    // 1. Verify curl argv security invariants (no -L, strict --proto, -- before URL, proxy & Authorization via stdin config)
    const httpsArgs = buildCurlArgv({
      curlBin: "/usr/bin/curl",
      url: new URL("https://api.github.com/repos/langchou/huma/releases/latest"),
      headers: {
        Accept: "application/vnd.github+json",
        Authorization: "Bearer ghp_super_secret",
      },
      timeoutMs: 15_000,
      proxyUrl: "http://alice:s3cr3t@127.0.0.1:7890",
      headerFile: "/tmp/h.txt",
      bodyFile: "/tmp/b.bin",
    });
    expect(httpsArgs.argv[1]).toBe("-q");
    expect(httpsArgs.argv).toContain("--proto");
    expect(httpsArgs.argv[httpsArgs.argv.indexOf("--proto") + 1]).toBe("=https");
    expect(httpsArgs.argv).not.toContain("--proxy");
    expect(httpsArgs.argv).not.toContain("-L");
    expect(httpsArgs.argv).not.toContain("--location");
    expect(httpsArgs.argv.slice(-2)).toEqual([
      "--",
      "https://api.github.com/repos/langchou/huma/releases/latest",
    ]);
    // Secret Authorization token and proxy credentials are NOT leaked in process argv; passed via stdin --config -
    expect(httpsArgs.argv.join(" ")).not.toContain("ghp_super_secret");
    expect(httpsArgs.argv.join(" ")).not.toContain("alice");
    expect(httpsArgs.argv.join(" ")).not.toContain("s3cr3t");
    expect(httpsArgs.argv).toContain("--config");
    expect(httpsArgs.stdinConfig).toContain('proxy = "http://alice:s3cr3t@127.0.0.1:7890"');
    expect(httpsArgs.stdinConfig).toContain("Authorization: Bearer ghp_super_secret");

    const loopbackArgs = buildCurlArgv({
      curlBin: "/usr/bin/curl",
      url: new URL(`${serverBaseUrl}/repos/langchou/huma/releases/latest`),
      headers: { "User-Agent": "huma-cli/test" },
      timeoutMs: 5_000,
      proxyUrl: null,
      headerFile: "/tmp/h.txt",
      bodyFile: "/tmp/b.bin",
    });
    expect(loopbackArgs.argv[loopbackArgs.argv.indexOf("--proto") + 1]).toBe("=http,https");
    expect(loopbackArgs.argv).toContain("--noproxy");

    // 2. parseCurlHeaderDump ignores proxy CONNECT tunnel header block and parses final origin status/headers
    const parsedProxyDump = parseCurlHeaderDump(
      "HTTP/1.1 200 Connection established\r\n\r\nHTTP/2 302 \r\nLocation: https://objects.githubusercontent.com/bin\r\nX-Test: ok\r\n\r\n",
    );
    expect(parsedProxyDump.status).toBe(302);
    expect(parsedProxyDump.headers.get("location")).toBe("https://objects.githubusercontent.com/bin");
    expect(parsedProxyDump.headers.get("x-test")).toBe("ok");

    // 3. Real /usr/bin/curl fallback succeeds for JSON metadata AND binary download when Bun fetch fails
    const failingFetch = (async () => {
      const err = new Error("The socket connection was closed unexpectedly") as Error & { code?: string };
      err.code = "ECONNRESET";
      throw err;
    }) as unknown as typeof fetch;

    const curlJsonRes = await resilientFetchWithRedirects(
      `${serverBaseUrl}/repos/langchou/huma/releases/latest`,
      {
        label: "release metadata",
        headers: { Accept: "application/vnd.github+json", "User-Agent": "huma-cli/test" },
        timeoutMs: 5_000,
        env: {},
        fetchImpl: failingFetch,
        allowCurlFallback: true,
        validateUrl: validateReleaseUrl,
        retryDelayMs: () => 5,
      },
    );
    expect(curlJsonRes.status).toBe(200);
    const curlJsonBody = (await curlJsonRes.json()) as { tag_name: string };
    expect(curlJsonBody.tag_name).toBe("v0.3.0");

    // Binary download via real /usr/bin/curl fallback preserves exact bytes & SHA-256
    const binaryPayload = new Uint8Array([0, 1, 2, 3, 255, 254, 127, 64, 99, 100]);
    mockState.binaryPayload = binaryPayload;
    const curlBinRes = await resilientFetchWithRedirects(
      `${serverBaseUrl}/downloads/v0.3.0/${CURRENT_PLATFORM_ASSET}`,
      {
        label: "asset download",
        headers: { "User-Agent": "huma-cli/test" },
        timeoutMs: 5_000,
        env: {},
        fetchImpl: failingFetch,
        allowCurlFallback: true,
        validateUrl: validateReleaseUrl,
        retryDelayMs: () => 5,
      },
    );
    expect(curlBinRes.status).toBe(200);
    const downloadedBytes = new Uint8Array(await curlBinRes.arrayBuffer());
    expect(computeSha256(downloadedBytes)).toBe(computeSha256(binaryPayload));
    expect(downloadedBytes.byteLength).toBe(binaryPayload.byteLength);

    // 4. Real /usr/bin/curl fallback rejects insecure redirect to remote HTTP host (manual redirect loop!)
    mockState.latestAssetsMode = "redirect-insecure";
    await expect(
      resilientFetchWithRedirects(
        `${serverBaseUrl}/downloads/v0.3.0/${CURRENT_PLATFORM_ASSET}`,
        {
          label: "asset download",
          headers: { "User-Agent": "huma-cli/test" },
          timeoutMs: 5_000,
          env: {},
          fetchImpl: failingFetch,
          allowCurlFallback: true,
          validateUrl: validateReleaseUrl,
          retryDelayMs: () => 5,
        },
      ),
    ).rejects.toThrow(/Refusing insecure redirected asset download URL/);
    mockState.latestAssetsMode = "valid";

    // 5. Protocol downgrade rejection (HTTPS -> HTTP even on loopback) on curl fallback path
    let curlCallsOnDowngrade = 0;
    await expect(
      resilientFetchWithRedirects("https://api.github.com/repos/langchou/huma/releases/latest", {
        label: "release metadata",
        headers: { Authorization: "Bearer secret" },
        timeoutMs: 5_000,
        env: { HTTPS_PROXY: "socks5://127.0.0.1:1080" },
        fetchImpl: (async () => {
          throw new Error("Bun fetch should be bypassed for SOCKS proxy");
        }) as unknown as typeof fetch,
        allowCurlFallback: true,
        curlRunner: async (req) => {
          curlCallsOnDowngrade += 1;
          expect(req.proxyUrl).toBe("socks5://127.0.0.1:1080");
          return new Response(null, {
            status: 302,
            headers: { Location: "http://127.0.0.1:9999/downgrade" },
          });
        },
        validateUrl: validateReleaseUrl,
        retryDelayMs: () => 5,
      }),
    ).rejects.toThrow(/Refusing protocol downgrade/);
    expect(curlCallsOnDowngrade).toBe(1);

    // 6. Cross-origin redirect via real /usr/bin/curl strips Authorization header while preserving User-Agent
    const observed: {
      hop1Auth: string | null;
      hop2Auth: string | null;
      hop2UserAgent: string | null;
    } = {
      hop1Auth: null,
      hop2Auth: "not-called",
      hop2UserAgent: null,
    };

    const targetServer = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch(req) {
        observed.hop2Auth = req.headers.get("authorization");
        observed.hop2UserAgent = req.headers.get("user-agent");
        return Response.json({ ok: true });
      },
    });
    const redirectServer = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch(req) {
        observed.hop1Auth = req.headers.get("authorization");
        return new Response(null, {
          status: 302,
          headers: { Location: `http://127.0.0.1:${targetServer.port}/final` },
        });
      },
    });

    try {
      const crossOriginRes = await resilientFetchWithRedirects(
        `http://127.0.0.1:${redirectServer.port}/start`,
        {
          label: "release metadata",
          headers: {
            Authorization: "Bearer top-secret-token",
            "User-Agent": "huma-cli/curl-test",
          },
          timeoutMs: 5_000,
          env: {},
          fetchImpl: failingFetch,
          allowCurlFallback: true,
          validateUrl: validateReleaseUrl,
          retryDelayMs: () => 5,
        },
      );
      expect(crossOriginRes.status).toBe(200);
      expect(await crossOriginRes.json()).toEqual({ ok: true });
      expect(observed.hop1Auth).toBe("Bearer top-secret-token");
      expect(observed.hop2Auth).toBeNull();
      expect(observed.hop2UserAgent).toBe("huma-cli/curl-test");
    } finally {
      redirectServer.stop(true);
      targetServer.stop(true);
    }

    // 7. Verify fetchSingleHopWithCurl cleans up temporary directories even on errors
    const beforeTmpCount = readdirSync(tmpdir()).filter((name) =>
      name.startsWith("huma-update-curl-"),
    ).length;
    await expect(
      fetchSingleHopWithCurl({
        url: new URL("http://127.0.0.1:1/unreachable"),
        headers: { "User-Agent": "huma-cli/test" },
        timeoutMs: 500,
        proxyUrl: null,
        env: {},
      }),
    ).rejects.toThrow(/curl/);
    const afterTmpCount = readdirSync(tmpdir()).filter((name) =>
      name.startsWith("huma-update-curl-"),
    ).length;
    expect(afterTmpCount).toBe(beforeTmpCount);
  });

  test("audit regressions: Bun ambient proxy bypass, scutil port/SOCKS/depth/short-CIDR, header CTLs, Proxy-Authorization, NO_PROXY='', and 1xx rejection", async () => {
    // 1. P1 #1: When resolvedProxy is null and ambient process.env has a proxy var, route via curl (--noproxy *)
    //    so Bun fetch() cannot accidentally leak traffic to ambient HTTP_PROXY/HTTPS_PROXY.
    let curlBypassCalls = 0;
    const bypassUnitRes = await resilientFetchWithRedirects(
      "https://api.github.com/repos/langchou/huma/releases/latest",
      {
        label: "release metadata",
        headers: { "User-Agent": "huma-cli/test" },
        timeoutMs: 5_000,
        env: { NO_PROXY: "api.github.com", HTTPS_PROXY: "http://127.0.0.1:9999" },
        ambientEnv: { HTTPS_PROXY: "http://127.0.0.1:9999" },
        allowCurlFallback: true,
        curlRunner: async (req) => {
          curlBypassCalls += 1;
          expect(req.proxyUrl).toBeNull();
          return Response.json({ tag_name: "v0.3.0" });
        },
        validateUrl: validateReleaseUrl,
      },
    );
    expect(bypassUnitRes.status).toBe(200);
    expect(curlBypassCalls).toBe(1);

    // End-to-end subprocess check: trap proxy in HTTP_PROXY/HTTPS_PROXY/ALL_PROXY must receive ZERO requests for loopback API
    let trapProxyHits = 0;
    const trapProxy = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch() {
        trapProxyHits += 1;
        return new Response("Trap proxy must not be contacted", { status: 500 });
      },
    });
    try {
      const trapUrl = `http://127.0.0.1:${trapProxy.port}`;
      const humaHome = createTempDir("huma-ambient-bypass-");
      const bypassProc = await runHuma(["update", "--check", "--json"], {
        humaHome,
        env: {
          HTTP_PROXY: trapUrl,
          http_proxy: trapUrl,
          HTTPS_PROXY: trapUrl,
          https_proxy: trapUrl,
          ALL_PROXY: trapUrl,
          all_proxy: trapUrl,
          HUMA_CURRENT_VERSION: "0.2.1",
        },
      });
      expect(bypassProc.exitCode).toBe(0);
      expect(JSON.parse(bypassProc.stdout).tagName).toBe("v0.3.0");
      expect(trapProxyHits).toBe(0);
    } finally {
      trapProxy.stop(true);
    }

    // 2. P1 #2: Bare scutil hosts require a valid port (port 0/99999/omitted must NOT silently default to port 80)
    //    and invalid HTTP/HTTPS scutil config must fall through to enabled SOCKS proxy.
    const invalidHttpsPortOnly = parseScutilProxyOutput(`<dictionary> {
  HTTPSEnable : 1
  HTTPSProxy : 127.0.0.1
  HTTPSPort : 0
  HTTPEnable : 1
  HTTPProxy : 127.0.0.1
  HTTPPort : 99999
  SOCKSEnable : 0
}`);
    expect(
      resolveProxyForUrl("https://api.github.com/repos/langchou/huma/releases/latest", {
        env: {},
        platform: "darwin",
        scutilConfig: invalidHttpsPortOnly,
      }),
    ).toBeNull();
    expect(
      resolveProxyForUrl("http://example.com/release", {
        env: {},
        platform: "darwin",
        scutilConfig: invalidHttpsPortOnly,
      }),
    ).toBeNull();

    const invalidHttpsWithValidSocks = parseScutilProxyOutput(`<dictionary> {
  HTTPSEnable : 1
  HTTPSProxy : 127.0.0.1
  HTTPSPort : 0
  HTTPEnable : 1
  HTTPProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSProxy : 127.0.0.1
  SOCKSPort : 1080
}`);
    expect(
      resolveProxyForUrl("https://api.github.com/repos/langchou/huma/releases/latest", {
        env: {},
        platform: "darwin",
        scutilConfig: invalidHttpsWithValidSocks,
      }),
    ).toEqual({
      url: "socks5h://127.0.0.1:1080",
      protocol: "socks5h:",
      source: "macos-scutil",
    });
    expect(
      resolveProxyForUrl("http://example.com/release", {
        env: {},
        platform: "darwin",
        scutilConfig: invalidHttpsWithValidSocks,
      }),
    ).toEqual({
      url: "socks5h://127.0.0.1:1080",
      protocol: "socks5h:",
      source: "macos-scutil",
    });

    // 3. P1 #3: parseScutilProxyOutput keeps depth synced across dotted/hyphenated/UUID nested keys,
    //    and matchesIpv4Cidr supports 1-4 octet right-zero-padded macOS CIDRs (169.254/16, 10/8, 172.16/12).
    const scopedWithSpecialKeys = `<dictionary> {
  __SCOPED__ : <dictionary> {
    en0.1 : <dictionary> {
      HTTPSEnable : 1
      HTTPSProxy : 10.9.9.9
      HTTPSPort : 8888
    }
    VPN-Work : <dictionary> {
      550E8400-E29B-41D4-A716-446655440000 : <array> {
        0 : ignored-entry
      }
      HTTPEnable : 1
      HTTPProxy : 10.8.8.8
      HTTPPort : 9999
    }
  }
  ExceptionsList : <array> {
    0 : *.local
    1 : 169.254/16
    2 : 10/8
    3 : 172.16/12
    4 : 192.168.1/24
  }
  HTTPSEnable : 1
  HTTPSProxy : 127.0.0.1
  HTTPSPort : 7890
}`;
    const parsedScoped = parseScutilProxyOutput(scopedWithSpecialKeys);
    expect(parsedScoped.httpsEnable).toBe(true);
    expect(parsedScoped.httpsProxy).toBe("127.0.0.1");
    expect(parsedScoped.httpsPort).toBe(7890);
    expect(parsedScoped.httpEnable).toBe(false);
    expect(parsedScoped.httpProxy).toBeUndefined();
    expect(parsedScoped.exceptionsList).toEqual([
      "*.local",
      "169.254/16",
      "10/8",
      "172.16/12",
      "192.168.1/24",
    ]);

    expect(shouldBypassProxy("http://169.254.1.2/meta", { env: {}, exceptionsList: parsedScoped.exceptionsList })).toBe(true);
    expect(shouldBypassProxy("http://169.255.0.1/meta", { env: {}, exceptionsList: parsedScoped.exceptionsList })).toBe(false);
    expect(shouldBypassProxy("http://10.42.0.1/meta", { env: {}, exceptionsList: parsedScoped.exceptionsList })).toBe(true);
    expect(shouldBypassProxy("http://11.0.0.1/meta", { env: {}, exceptionsList: parsedScoped.exceptionsList })).toBe(false);
    expect(shouldBypassProxy("http://172.16.0.1/meta", { env: {}, exceptionsList: parsedScoped.exceptionsList })).toBe(true);
    expect(shouldBypassProxy("http://172.31.255.255/meta", { env: {}, exceptionsList: parsedScoped.exceptionsList })).toBe(true);
    expect(shouldBypassProxy("http://172.32.0.1/meta", { env: {}, exceptionsList: parsedScoped.exceptionsList })).toBe(false);
    expect(shouldBypassProxy("http://192.168.1.99/meta", { env: {}, exceptionsList: parsedScoped.exceptionsList })).toBe(true);
    expect(shouldBypassProxy("http://192.168.2.99/meta", { env: {}, exceptionsList: parsedScoped.exceptionsList })).toBe(false);

    // 4. P2 #2a: Header CTL tightening rejects vertical tab, form feed, ESC, CR/LF/NUL, and invalid header names
    for (const badValue of ["ok\x0bval", "ok\x0cval", "ok\x1b[31m", "ok\r\nX-Evil: 1", "ok\x00val"]) {
      expect(() =>
        buildCurlArgv({
          curlBin: "/usr/bin/curl",
          url: new URL("https://api.github.com/repos/langchou/huma/releases/latest"),
          headers: { "X-Custom": badValue },
          timeoutMs: 5_000,
          proxyUrl: null,
          headerFile: "/tmp/h.txt",
          bodyFile: "/tmp/b.bin",
        }),
      ).toThrow(/Invalid HTTP header/);
    }
    expect(() =>
      buildCurlArgv({
        curlBin: "/usr/bin/curl",
        url: new URL("https://api.github.com/repos/langchou/huma/releases/latest"),
        headers: { "Bad Header": "value" },
        timeoutMs: 5_000,
        proxyUrl: null,
        headerFile: "/tmp/h.txt",
        bodyFile: "/tmp/b.bin",
      }),
    ).toThrow(/Invalid HTTP header/);

    // 5. P2 #2b: Cross-origin redirect strips Proxy-Authorization in addition to Authorization
    const seenRedirectHeaders: Array<Record<string, string | null>> = [];
    const paTargetServer = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch(req) {
        seenRedirectHeaders.push({
          auth: req.headers.get("authorization"),
          proxyAuth: req.headers.get("proxy-authorization"),
        });
        return Response.json({ ok: true });
      },
    });
    const paRedirectServer = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch(req) {
        seenRedirectHeaders.push({
          auth: req.headers.get("authorization"),
          proxyAuth: req.headers.get("proxy-authorization"),
        });
        return new Response(null, {
          status: 302,
          headers: { Location: `http://127.0.0.1:${paTargetServer.port}/dest` },
        });
      },
    });
    try {
      const paRes = await resilientFetchWithRedirects(
        `http://127.0.0.1:${paRedirectServer.port}/start`,
        {
          label: "release metadata",
          headers: {
            Authorization: "Bearer auth-secret",
            "Proxy-Authorization": "Basic cHJveHk6c2VjcmV0",
          },
          timeoutMs: 5_000,
          env: {},
          fetchImpl: (async () => {
            throw new Error("ECONNRESET forced curl fallback");
          }) as unknown as typeof fetch,
          allowCurlFallback: true,
          validateUrl: validateReleaseUrl,
          retryDelayMs: () => 5,
        },
      );
      expect(paRes.status).toBe(200);
      expect(seenRedirectHeaders).toEqual([
        { auth: "Bearer auth-secret", proxyAuth: "Basic cHJveHk6c2VjcmV0" },
        { auth: null, proxyAuth: null },
      ]);
    } finally {
      paRedirectServer.stop(true);
      paTargetServer.stop(true);
    }

    // 6. P2 #2c: Empty NO_PROXY="" must not shadow non-empty lowercase no_proxy
    expect(
      shouldBypassProxy("https://corp.example/api", {
        env: { NO_PROXY: "", no_proxy: "corp.example" },
      }),
    ).toBe(true);
    expect(
      shouldBypassProxy("https://corp.example/api", {
        env: { NO_PROXY: "   ", no_proxy: ".corp.example" },
      }),
    ).toBe(true);

    // 7. P2 #2d: parseCurlHeaderDump rejects final 1xx status while allowing 100 Continue -> 200 OK
    expect(() => parseCurlHeaderDump("HTTP/1.1 100 Continue\r\n\r\n")).toThrow(/non-final HTTP status 100/);
    expect(() =>
      parseCurlHeaderDump("HTTP/1.1 200 Connection established\r\n\r\nHTTP/1.1 100 Continue\r\n\r\n"),
    ).toThrow(/non-final HTTP status 100/);
    const after100 = parseCurlHeaderDump(
      "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n",
    );
    expect(after100.status).toBe(200);
    expect(after100.headers.get("content-type")).toBe("application/json");
  });
});

describe("Magpie-grade updater: latest.json manifest, SHA256SUMS, mirror/proxy prefs, Range resume, and live progress", () => {
  test("parseReleaseManifest and dual-source fetchReleaseInfo support latest.json, 404 fallback, and API 403/429 rate-limit fallback", async () => {
    const payloadBytes = new TextEncoder().encode("#!/bin/sh\necho 'huma-v0.4.0-manifest'\n");
    const payloadSha = computeSha256(payloadBytes);

    // 1. Pure parseReleaseManifest with notesByLocale fallback and SHA256SUMS derivation
    const parsed = parseReleaseManifest(
      {
        schemaVersion: 1,
        version: "0.4.0",
        tag: "v0.4.0",
        name: "Huma v0.4.0",
        publishedAt: "2026-12-02T12:00:00Z",
        releaseUrl: "https://github.com/langchou/huma/releases/tag/v0.4.0",
        notesByLocale: {
          en: "- Rate-limit-free latest.json feed",
          "zh-CN": "- 支持无速率限制的 latest.json 静态清单",
        },
        checksumsFile: "SHA256SUMS",
        assets: {
          [CURRENT_PLATFORM_ASSET]: {
            url: `https://github.com/langchou/huma/releases/download/v0.4.0/${CURRENT_PLATFORM_ASSET}`,
            size: payloadBytes.byteLength,
            sha256: payloadSha,
          },
        },
      },
      {
        repo: "langchou/huma",
        manifestUrl: "https://github.com/langchou/huma/releases/latest/download/latest.json",
      },
    );
    expect(parsed.version).toBe("0.4.0");
    expect(parsed.tagName).toBe("v0.4.0");
    expect(parsed.checksumsFile).toBe("SHA256SUMS");
    expect(extractLocalizedReleaseNotes(parsed.body, "en")).toContain("latest.json feed");
    expect(extractLocalizedReleaseNotes(parsed.body, "zh-CN")).toContain("静态清单");
    const derivedSums = parsed.assets.find((a) => a.name === "SHA256SUMS");
    expect(derivedSums?.browserDownloadUrl).toBe(
      "https://github.com/langchou/huma/releases/download/v0.4.0/SHA256SUMS",
    );

    // Reject mismatched version/tag or unsupported schemaVersion
    expect(() =>
      parseReleaseManifest(
        { schemaVersion: 2, version: "0.4.0", tag: "v0.4.0" },
        { repo: "langchou/huma", manifestUrl: "https://github.com/langchou/huma/releases/latest/download/latest.json" },
      ),
    ).toThrow(/Unsupported release manifest schemaVersion/);
    expect(() =>
      parseReleaseManifest(
        { schemaVersion: 1, version: "0.4.0", tag: "v0.3.9" },
        { repo: "langchou/huma", manifestUrl: "https://github.com/langchou/huma/releases/latest/download/latest.json" },
      ),
    ).toThrow(/Mismatched release manifest/);

    // 2. Local server: latest.json primary fetch + unified SHA256SUMS end-to-end self-update (NO checksums.txt!)
    let manifestHits = 0;
    let manifestStatus = 200;
    let sumsMode: "valid" | "mismatch" | "missing-entry" = "valid";
    const manifestServer = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch(req) {
        const url = new URL(req.url);
        if (url.pathname === "/releases/latest/download/latest.json") {
          manifestHits += 1;
          if (manifestStatus !== 200) {
            return new Response("Not Found", { status: manifestStatus });
          }
          return Response.json({
            schemaVersion: 1,
            version: "0.4.0",
            tag: "v0.4.0",
            name: "Huma v0.4.0",
            publishedAt: "2026-12-02T12:00:00Z",
            releaseUrl: "https://github.com/langchou/huma/releases/tag/v0.4.0",
            notes: BILINGUAL_RELEASE_BODY,
            checksumsFile: "SHA256SUMS",
            assets: {
              [CURRENT_PLATFORM_ASSET]: {
                url: `${url.origin}/releases/latest/download/${CURRENT_PLATFORM_ASSET}`,
                size: payloadBytes.byteLength,
                sha256: payloadSha,
              },
            },
          });
        }
        if (url.pathname === `/releases/latest/download/${CURRENT_PLATFORM_ASSET}`) {
          return new Response(payloadBytes, {
            status: 200,
            headers: { "Content-Length": String(payloadBytes.byteLength) },
          });
        }
        if (url.pathname === "/releases/latest/download/SHA256SUMS") {
          if (sumsMode === "mismatch") {
            return new Response(`${"f".repeat(64)}  ${CURRENT_PLATFORM_ASSET}\n`, { status: 200 });
          }
          if (sumsMode === "missing-entry") {
            return new Response(`${payloadSha}  huma-other-platform\n`, { status: 200 });
          }
          return new Response(`${payloadSha}  ${CURRENT_PLATFORM_ASSET}\n`, { status: 200 });
        }
        return new Response("Not Found", { status: 404 });
      },
    });

    try {
      const manifestUrl = `http://127.0.0.1:${manifestServer.port}/releases/latest/download/latest.json`;
      const humaHome = createTempDir("huma-manifest-home-");
      const binDir = createTempDir("huma-manifest-bin-");
      const targetBin = join(binDir, "huma");
      writeFileSync(targetBin, "old-v0.2.6");
      chmodSync(targetBin, 0o755);

      // Primary latest.json fetch skips GitHub API completely and verifies unified SHA256SUMS
      const updRes = await performSelfUpdate({
        humaHome,
        apiBase: serverBaseUrl,
        manifestUrl,
        currentVersion: "0.2.6",
        installMethod: "standalone-binary",
        binaryPath: targetBin,
        json: true,
        restartServices: false,
      });
      expect(updRes.status).toBe("updated");
      expect(updRes.targetVersion).toBe("0.4.0");
      expect(updRes.checksumVerified).toBe(true);
      expect(manifestHits).toBe(1);
      expect(mockState.latestRequestCount).toBe(0); // API never called!
      expect(readFileSync(targetBin, "utf-8")).toBe(new TextDecoder().decode(payloadBytes));

      // Fail closed on SHA256SUMS mismatch
      writeFileSync(targetBin, "untouched-before-bad-sums");
      sumsMode = "mismatch";
      await expect(
        performSelfUpdate({
          humaHome,
          apiBase: serverBaseUrl,
          manifestUrl,
          currentVersion: "0.2.6",
          installMethod: "standalone-binary",
          binaryPath: targetBin,
          json: true,
          restartServices: false,
        }),
      ).rejects.toThrow(/SHA-256 checksum mismatch/i);
      expect(readFileSync(targetBin, "utf-8")).toBe("untouched-before-bad-sums");

      // Fail closed on missing entry in SHA256SUMS
      sumsMode = "missing-entry";
      await expect(
        performSelfUpdate({
          humaHome,
          apiBase: serverBaseUrl,
          manifestUrl,
          currentVersion: "0.2.6",
          installMethod: "standalone-binary",
          binaryPath: targetBin,
          json: true,
          restartServices: false,
        }),
      ).rejects.toThrow(/not found in SHA256SUMS/i);
      expect(readFileSync(targetBin, "utf-8")).toBe("untouched-before-bad-sums");

      // 3. When latest.json returns 404 (e.g. legacy v0.2.6 release), falls back seamlessly to GitHub API
      sumsMode = "valid";
      manifestStatus = 404;
      const apiFallbackRelease = await fetchReleaseInfo({
        apiBase: serverBaseUrl,
        manifestUrl,
        env: {},
      });
      expect(apiFallbackRelease.tagName).toBe("v0.3.0");
      expect(mockState.latestRequestCount).toBe(1);
    } finally {
      manifestServer.stop(true);
    }

    // 4. GitHub API HTTP 403/429 rate-limit seamlessly falls back to static latest.json
    const seenUrls: string[] = [];
    const rateLimitRelease = await fetchReleaseInfo({
      apiBase: "https://api.github.com",
      env: {},
      fetchImpl: (async (input: string | URL | Request) => {
        const href = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
        seenUrls.push(href);
        if (href.startsWith("https://api.github.com/")) {
          return Response.json({ message: "API rate limit exceeded" }, { status: 403 });
        }
        if (href === "https://github.com/langchou/huma/releases/latest/download/latest.json") {
          return Response.json({
            schemaVersion: 1,
            version: "0.4.1",
            tag: "v0.4.1",
            name: "Huma v0.4.1",
            notes: "- Delivered via rate-limit-free latest.json",
            checksumsFile: "SHA256SUMS",
            assets: {},
          });
        }
        return new Response("Not Found", { status: 404 });
      }) as unknown as typeof fetch,
    });
    expect(rateLimitRelease.version).toBe("0.4.1");
    expect(seenUrls).toEqual([
      "https://api.github.com/repos/langchou/huma/releases/latest",
      "https://github.com/langchou/huma/releases/latest/download/latest.json",
    ]);
  });

  test("shared config.update preferences (mirror & proxy), strict mirror validation, and mirror-to-direct failover", async () => {
    const humaHome = createTempDir("huma-update-prefs-");
    writeFileSync(
      join(humaHome, "config.json"),
      JSON.stringify({
        deviceId: "dev-prefs",
        update: {
          mirror: "https://ghproxy.example.com/prefix/",
          proxy: "http://127.0.0.1:8899",
        },
      }),
    );

    expect(readUpdatePreferences(humaHome)).toEqual({
      mirror: "https://ghproxy.example.com/prefix/",
      proxy: "http://127.0.0.1:8899",
    });
    expect(readUpdatePreferences(createTempDir("huma-empty-prefs-"))).toEqual({});

    // Mirror validation: HTTPS-only (loopback HTTP allowed for tests), no creds/query/hash/controls
    expect(validateMirrorUrl("https://ghproxy.example.com/prefix/")).toBe("https://ghproxy.example.com/prefix");
    expect(validateMirrorUrl("http://127.0.0.1:8080/gh/")).toBe("http://127.0.0.1:8080/gh");
    expect(validateMirrorUrl("http://mirror.example.com/gh")).toBeNull();
    expect(validateMirrorUrl("https://user:pass@mirror.example.com")).toBeNull();
    expect(validateMirrorUrl("https://mirror.example.com?q=1")).toBeNull();
    expect(validateMirrorUrl("https://mirror.example.com#frag")).toBeNull();
    expect(validateMirrorUrl("https://mirror.example.com\nX-Evil: 1")).toBeNull();
    expect(validateMirrorUrl("file:///etc/passwd")).toBeNull();

    // URL rewriting only rewrites https://github.com/...
    expect(
      rewriteUrlWithMirror(
        "https://github.com/langchou/huma/releases/download/v0.2.7/huma-darwin-arm64",
        "https://ghproxy.example.com/prefix/",
      ),
    ).toBe("https://ghproxy.example.com/prefix/https://github.com/langchou/huma/releases/download/v0.2.7/huma-darwin-arm64");
    expect(rewriteUrlWithMirror("https://evil.example/file", "https://ghproxy.example.com")).toBeNull();

    // Proxy precedence: HUMA_UPDATE_PROXY > config.update.proxy > HTTPS_PROXY > scutil, always bypassing loopback
    expect(
      resolveProxyForUrl("https://api.github.com/repos/langchou/huma/releases/latest", {
        env: { HTTPS_PROXY: "http://127.0.0.1:7890" },
        updateProxy: "http://127.0.0.1:8899",
      }),
    ).toEqual({
      url: "http://127.0.0.1:8899",
      protocol: "http:",
      source: "update-config",
    });
    expect(
      resolveProxyForUrl("https://api.github.com/repos/langchou/huma/releases/latest", {
        env: { HUMA_UPDATE_PROXY: "socks5h://127.0.0.1:1080", HTTPS_PROXY: "http://127.0.0.1:7890" },
        updateProxy: "http://127.0.0.1:8899",
      }),
    ).toEqual({
      url: "socks5h://127.0.0.1:1080",
      protocol: "socks5h:",
      source: "env",
    });
    expect(
      resolveProxyForUrl("http://127.0.0.1:9999/test", {
        env: { HUMA_UPDATE_PROXY: "http://127.0.0.1:8899" },
        updateProxy: "http://127.0.0.1:8899",
      }),
    ).toBeNull();

    // Live local mirror server succeeds WITHOUT sending Authorization header
    const mirrorPayload = new TextEncoder().encode("mirrored-binary-payload-v0.2.7");
    const mirrorObserved: { path: string | null; auth: string | null } = { path: null, auth: "unset" };
    const mirrorServer = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch(req) {
        const url = new URL(req.url);
        mirrorObserved.path = url.pathname;
        mirrorObserved.auth = req.headers.get("authorization");
        return new Response(mirrorPayload, {
          status: 200,
          headers: { "Content-Length": String(mirrorPayload.byteLength) },
        });
      },
    });
    try {
      const mirroredBytes = await downloadBytesResilient(
        "https://github.com/langchou/huma/releases/download/v0.2.7/huma-darwin-arm64",
        {
          label: "asset download",
          headers: { Authorization: "Bearer must-not-leak-to-mirror", "User-Agent": "huma-cli/test" },
          mirrorUrl: `http://127.0.0.1:${mirrorServer.port}/gh`,
          validateUrl: validateReleaseUrl,
          env: {},
          retryDelayMs: () => 5,
        },
      );
      expect(computeSha256(mirroredBytes)).toBe(computeSha256(mirrorPayload));
      expect(mirrorObserved.path).toBe(
        "/gh/https://github.com/langchou/huma/releases/download/v0.2.7/huma-darwin-arm64",
      );
      expect(mirrorObserved.auth).toBeNull();
    } finally {
      mirrorServer.stop(true);
    }

    // Mirror failure automatically fails over cleanly to direct GitHub URL and resets progress
    const directPayload = new TextEncoder().encode("direct-github-fallback-bytes");
    const attemptedUrls: string[] = [];
    let progressResets = 0;
    const failoverBytes = await downloadBytesResilient(
      "https://github.com/langchou/huma/releases/download/v0.2.7/huma-darwin-arm64",
      {
        label: "asset download",
        headers: { "User-Agent": "huma-cli/test" },
        mirrorUrl: "https://broken-mirror.example.com/gh",
        validateUrl: validateReleaseUrl,
        env: {},
        maxResumeRetries: 1,
        retryDelayMs: () => 5,
        onResetProgress: () => {
          progressResets += 1;
        },
        fetchImpl: (async (input: string | URL | Request) => {
          const href = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
          attemptedUrls.push(href);
          if (href.startsWith("https://broken-mirror.example.com/")) {
            return new Response("Bad Gateway", { status: 502 });
          }
          return new Response(directPayload, {
            status: 200,
            headers: { "Content-Length": String(directPayload.byteLength) },
          });
        }) as unknown as typeof fetch,
      },
    );
    expect(computeSha256(failoverBytes)).toBe(computeSha256(directPayload));
    expect(attemptedUrls[0]).toBe(
      "https://broken-mirror.example.com/gh/https://github.com/langchou/huma/releases/download/v0.2.7/huma-darwin-arm64",
    );
    expect(attemptedUrls[attemptedUrls.length - 1]).toBe(
      "https://github.com/langchou/huma/releases/download/v0.2.7/huma-darwin-arm64",
    );
    expect(progressResets).toBeGreaterThanOrEqual(1);
  });

  test("downloadBytesResilient handles HTTP Range 206 resume, 416 full restart, and 30s-style idle stall watchdog", async () => {
    const fullData = Buffer.alloc(60_000);
    for (let i = 0; i < fullData.byteLength; i += 1) {
      fullData[i] = (i * 31 + 7) & 0xff;
    }
    const expectedHash = computeSha256(fullData);

    // Real node:http TCP server so mid-stream socket.destroy() produces genuine ECONNRESET / socket-closed drops
    let range206Requests = 0;
    const seenRangeHeaders: Array<string | null> = [];
    const rangeServer = createServer((req, res) => {
      const url = new URL(req.url ?? "/", "http://127.0.0.1");

      if (url.pathname === "/range-206") {
        range206Requests += 1;
        const rangeHeader = req.headers.range ?? null;
        seenRangeHeaders.push(rangeHeader);

        if (!rangeHeader) {
          res.writeHead(200, {
            "Content-Length": String(fullData.byteLength),
            ETag: '"v040-strong"',
          });
          res.write(fullData.subarray(0, 20_000));
          setTimeout(() => res.socket?.destroy(), 15);
          return;
        }

        const match = /^bytes=(\d+)-$/.exec(rangeHeader);
        const start = match ? Number.parseInt(match[1]!, 10) : 0;
        if (start === 20_000) {
          res.writeHead(206, {
            "Content-Range": `bytes 20000-${fullData.byteLength - 1}/${fullData.byteLength}`,
            "Content-Length": String(fullData.byteLength - 20_000),
          });
          res.write(fullData.subarray(20_000, 40_000));
          setTimeout(() => res.socket?.destroy(), 15);
          return;
        }

        const rest = fullData.subarray(start);
        res.writeHead(206, {
          "Content-Range": `bytes ${start}-${fullData.byteLength - 1}/${fullData.byteLength}`,
          "Content-Length": String(rest.byteLength),
        });
        res.end(rest);
        return;
      }

      if (url.pathname === "/range-416") {
        const rangeHeader = req.headers.range ?? null;
        seenRangeHeaders.push(rangeHeader);
        if (seenRangeHeaders.length === 1) {
          res.writeHead(200, { "Content-Length": String(fullData.byteLength) });
          res.write(fullData.subarray(0, 10_000));
          setTimeout(() => res.socket?.destroy(), 15);
          return;
        }
        if (rangeHeader) {
          res.writeHead(416);
          res.end("Range Not Satisfiable");
          return;
        }
        res.writeHead(200, { "Content-Length": String(fullData.byteLength) });
        res.end(fullData);
        return;
      }

      if (url.pathname === "/slow-active") {
        res.writeHead(200, { "Content-Length": String(fullData.byteLength) });
        let idx = 0;
        const sendNext = () => {
          if (idx >= 4) {
            res.end();
            return;
          }
          res.write(fullData.subarray(idx * 15_000, (idx + 1) * 15_000));
          idx += 1;
          setTimeout(sendNext, 70);
        };
        setTimeout(sendNext, 70);
        return;
      }

      if (url.pathname === "/stall-then-recover") {
        const rangeHeader = req.headers.range ?? null;
        if (!rangeHeader) {
          res.writeHead(200, { "Content-Length": String(fullData.byteLength) });
          res.write(fullData.subarray(0, 15_000));
          // Intentionally stall until client idle watchdog aborts
          const timer = setTimeout(() => {
            try {
              res.end();
            } catch {
              // ignore
            }
          }, 2_000);
          res.on("close", () => clearTimeout(timer));
          return;
        }
        const match = /^bytes=(\d+)-$/.exec(rangeHeader);
        const start = match ? Number.parseInt(match[1]!, 10) : 0;
        const rest = fullData.subarray(start);
        res.writeHead(206, {
          "Content-Range": `bytes ${start}-${fullData.byteLength - 1}/${fullData.byteLength}`,
          "Content-Length": String(rest.byteLength),
        });
        res.end(rest);
        return;
      }

      res.writeHead(404);
      res.end("Not Found");
    });

    await new Promise<void>((resolveListen) => rangeServer.listen(0, "127.0.0.1", resolveListen));
    const addr = rangeServer.address() as { port: number };

    try {
      const base = `http://127.0.0.1:${addr.port}`;
      const progressEvents: Array<{ received: number; total: number | null }> = [];
      const resumed = await downloadBytesResilient(`${base}/range-206`, {
        label: "asset download",
        headers: { "User-Agent": "huma-cli/test" },
        env: {},
        ambientEnv: {}, // Exercise Bun fetch streaming Range resume directly
        validateUrl: validateReleaseUrl,
        retryDelayMs: () => 5,
        onProgress: (received, total) => progressEvents.push({ received, total }),
      });
      expect(computeSha256(resumed)).toBe(expectedHash);
      expect(range206Requests).toBe(3);
      expect(seenRangeHeaders).toEqual([null, "bytes=20000-", "bytes=40000-"]);
      expect(progressEvents.length).toBeGreaterThanOrEqual(3);
      expect(progressEvents[progressEvents.length - 1]).toEqual({
        received: fullData.byteLength,
        total: fullData.byteLength,
      });

      // Also verify Range 206 resume works cleanly through the /usr/bin/curl streaming path
      range206Requests = 0;
      seenRangeHeaders.length = 0;
      const resumedViaCurl = await downloadBytesResilient(`${base}/range-206`, {
        label: "asset download",
        headers: { "User-Agent": "huma-cli/test" },
        env: {},
        ambientEnv: { HTTPS_PROXY: "http://127.0.0.1:1" }, // Forces curl streaming path with --noproxy *
        validateUrl: validateReleaseUrl,
        retryDelayMs: () => 5,
      });
      expect(computeSha256(resumedViaCurl)).toBe(expectedHash);
      expect(range206Requests).toBe(3);
      expect(seenRangeHeaders).toEqual([null, "bytes=20000-", "bytes=40000-"]);

      // 2. HTTP 416 Range Not Satisfiable falls back cleanly to full byte-0 restart
      seenRangeHeaders.length = 0;
      let resetCount416 = 0;
      const recovered416 = await downloadBytesResilient(`${base}/range-416`, {
        label: "asset download",
        headers: { "User-Agent": "huma-cli/test" },
        env: {},
        ambientEnv: {},
        validateUrl: validateReleaseUrl,
        retryDelayMs: () => 5,
        onResetProgress: () => {
          resetCount416 += 1;
        },
      });
      expect(computeSha256(recovered416)).toBe(expectedHash);
      expect(seenRangeHeaders).toEqual([null, "bytes=10000-", null]);
      expect(resetCount416).toBe(1);

      // 3. Slow-but-active stream exceeding idleTimeoutMs in total duration SUCCEEDS (watchdog resets per chunk)
      const slowActive = await downloadBytesResilient(`${base}/slow-active`, {
        label: "asset download",
        headers: { "User-Agent": "huma-cli/test" },
        idleTimeoutMs: 180,
        env: {},
        ambientEnv: {},
        validateUrl: validateReleaseUrl,
        retryDelayMs: () => 5,
      });
      expect(computeSha256(slowActive)).toBe(expectedHash);

      // 4. Stalled stream trips idle watchdog and resumes cleanly via Range: bytes=15000-
      const stallRecovered = await downloadBytesResilient(`${base}/stall-then-recover`, {
        label: "asset download",
        headers: { "User-Agent": "huma-cli/test" },
        idleTimeoutMs: 150,
        maxResumeRetries: 2,
        env: {},
        ambientEnv: {},
        validateUrl: validateReleaseUrl,
        retryDelayMs: () => 10,
      });
      expect(computeSha256(stallRecovered)).toBe(expectedHash);
    } finally {
      rangeServer.closeAllConnections?.();
      rangeServer.close();
    }
  });

  test("progress formatter and reporter render rolling 3s speed, ~10Hz TTY \\r lines, non-TTY milestones, and stay silent in --json mode", async () => {
    // 1. RollingSpeedTracker (3-second window + restart reset)
    const tracker = new RollingSpeedTracker(3_000);
    expect(tracker.record(0, 1_000)).toBe(0);
    // 5 MiB in 1s => 5 MiB/s
    expect(tracker.record(5 * 1024 * 1024, 2_000)).toBeCloseTo(5 * 1024 * 1024, -2);
    // 15 MiB total at t=4_000ms (15 MiB over 3s) => 5 MiB/s
    expect(tracker.record(15 * 1024 * 1024, 4_000)).toBeCloseTo(5 * 1024 * 1024, -2);
    // Advance past 3s window with faster rate: 25 MiB at t=5_000ms => window [2_000..5_000] has +20 MiB in 3s (~6.67 MiB/s)
    expect(tracker.record(25 * 1024 * 1024, 5_000)).toBeCloseTo((20 * 1024 * 1024) / 3, -2);
    // Restart drop resets rolling speed cleanly to 0
    expect(tracker.record(0, 5_500)).toBe(0);

    // 2. Exact human-readable line format
    const formatted = formatDownloadProgressLine({
      receivedBytes: Math.round(18.3 * 1024 * 1024),
      totalBytes: Math.round(43.6 * 1024 * 1024),
      percent: 42,
      bytesPerSecond: 5.2 * 1024 * 1024,
      done: false,
    });
    expect(formatted).toBe("  42%  18.3 / 43.6 MB · 5.2 MB/s");

    // 3. TTY mode throttles `\r` updates to ~10 Hz (100ms) and terminates cleanly with `\n` on finish
    let fakeNow = 1_000;
    const ttyWrites: string[] = [];
    const total = 10 * 1024 * 1024;
    const ttyReporter = createDownloadProgressReporter({
      isTTY: true,
      write: (chunk) => ttyWrites.push(chunk),
      now: () => fakeNow,
      minIntervalMs: 100,
    });
    ttyReporter.update(1 * 1024 * 1024, total); // emitted (t=1000)
    fakeNow = 1_030;
    ttyReporter.update(2 * 1024 * 1024, total); // throttled (<100ms)
    fakeNow = 1_080;
    ttyReporter.update(3 * 1024 * 1024, total); // throttled (<100ms)
    fakeNow = 1_120;
    ttyReporter.update(4 * 1024 * 1024, total); // emitted (dt=120ms >= 100ms)
    fakeNow = 1_500;
    ttyReporter.finish(true, total, total); // always emits final 100% + \n
    expect(ttyWrites).toHaveLength(3);
    expect(ttyWrites[0]).toStartWith("\r");
    expect(ttyWrites[0]).toContain("10%");
    expect(ttyWrites[1]).toContain("40%");
    expect(ttyWrites[2]).toContain("100%");
    expect(ttyWrites[2]).toEndWith("\n");

    // 4. Non-TTY mode emits clean 25% / 50% / 75% / 100% newline milestones
    let nonTtyNow = 1_000;
    const nonTtyWrites: string[] = [];
    const nonTtyReporter = createDownloadProgressReporter({
      isTTY: false,
      write: (chunk) => nonTtyWrites.push(chunk),
      now: () => nonTtyNow,
    });
    for (const pct of [5, 15, 25, 30, 50, 60, 75, 90]) {
      nonTtyNow += 100;
      nonTtyReporter.update(Math.round((pct / 100) * total), total);
    }
    nonTtyNow += 100;
    nonTtyReporter.finish(true, total, total);
    expect(nonTtyWrites).toHaveLength(4);
    expect(nonTtyWrites[0]).toContain("25%");
    expect(nonTtyWrites[1]).toContain("50%");
    expect(nonTtyWrites[2]).toContain("75%");
    expect(nonTtyWrites[3]).toContain("100%");
    for (const line of nonTtyWrites) {
      expect(line).not.toContain("\r");
      expect(line).toEndWith("\n");
    }

    // 5. Silent / --json mode writes ZERO progress output (unit + CLI subprocess)
    const silentWrites: string[] = [];
    const silentReporter = createDownloadProgressReporter({
      isTTY: true,
      silent: true,
      write: (chunk) => silentWrites.push(chunk),
    });
    silentReporter.update(5 * 1024 * 1024, total);
    silentReporter.finish(true, total, total);
    expect(silentWrites).toEqual([]);

    const humaHome = createTempDir("huma-json-progress-home-");
    const binDir = createTempDir("huma-json-progress-bin-");
    const dummyBinary = join(binDir, "huma");
    writeFileSync(dummyBinary, "old-v0.2.1");
    chmodSync(dummyBinary, 0o755);
    const jsonDry = await runHuma(["update", "--dry-run", "--json"], {
      humaHome,
      env: {
        HUMA_CURRENT_VERSION: "0.2.1",
        HUMA_INSTALL_METHOD: "standalone-binary",
        HUMA_BINARY_PATH: dummyBinary,
      },
    });
    expect(jsonDry.exitCode).toBe(0);
    expect(jsonDry.stderr).toBe("");
    const parsedDry = JSON.parse(jsonDry.stdout);
    expect(parsedDry.status).toBe("dry-run");
    expect(parsedDry.checksumVerified).toBe(true);
  });

  test("audit regression suite: mirror integrity isolation, manifest host validation, mirror SHA-256 failover, compressed Content-Length, and mirror smuggling checks", async () => {
    // 1. P1 #3: Bare trailing '?' / '#' / spaces in mirror URL and embedded credentials in targetUrl must be rejected
    expect(validateMirrorUrl("https://mirror.example.com/p?")).toBeNull();
    expect(validateMirrorUrl("https://mirror.example.com/p#")).toBeNull();
    expect(validateMirrorUrl("https://mirror.example.com/with space")).toBeNull();
    expect(
      rewriteUrlWithMirror(
        "https://user:pass@github.com/langchou/huma/releases/download/v0.2.7/huma-darwin-arm64",
        "https://mirror.example.com/gh",
      ),
    ).toBeNull();

    // 2. P0 #1: parseReleaseManifest rejects untrusted asset hosts when downloadBase is unset
    expect(() =>
      parseReleaseManifest(
        {
          schemaVersion: 1,
          version: "0.2.7",
          tag: "v0.2.7",
          assets: {
            "huma-darwin-arm64": {
              url: "https://evil.example.com/huma-darwin-arm64",
              size: 100,
            },
          },
        },
        {
          repo: "langchou/huma",
          manifestUrl: "https://github.com/langchou/huma/releases/latest/download/latest.json",
        },
      ),
    ).toThrow(/untrusted release manifest asset host/i);

    // Canonical GitHub hosts are accepted
    const validHostsManifest = parseReleaseManifest(
      {
        schemaVersion: 1,
        version: "0.2.7",
        tag: "v0.2.7",
        assets: {
          "huma-darwin-arm64": {
            url: "https://release-assets.githubusercontent.com/langchou/huma/huma-darwin-arm64",
            size: 100,
          },
          "huma-linux-x64": {
            url: "https://objects.githubusercontent.com/langchou/huma/huma-linux-x64",
            size: 100,
          },
        },
      },
      {
        repo: "langchou/huma",
        manifestUrl: "https://github.com/langchou/huma/releases/latest/download/latest.json",
      },
    );
    expect(validHostsManifest.assets.some((a) => a.name === "huma-darwin-arm64")).toBe(true);
    expect(validHostsManifest.assets.some((a) => a.name === "huma-linux-x64")).toBe(true);

    // 3. P1 #2: Accept-Encoding: identity is sent by default, and compressed Content-Length does not fail decompressed fetch stream
    const observedHeaders: { acceptEncoding: string | null } = { acceptEncoding: null };
    const uncompressedText = "a".repeat(2_048);
    const compressedResBytes = await downloadBytesResilient(
      "https://github.com/langchou/huma/releases/download/v0.2.7/SHA256SUMS",
      {
        label: "checksums",
        headers: { "User-Agent": "huma-cli/test" },
        validateUrl: validateReleaseUrl,
        env: {},
        retryDelayMs: () => 5,
        fetchImpl: (async (_input: string | URL | Request, init?: RequestInit) => {
          const hdrs = new Headers(init?.headers);
          observedHeaders.acceptEncoding = hdrs.get("accept-encoding");
          // Simulate transparent fetch decompression where wire Content-Length (120) < decompressed body (2048)
          return new Response(uncompressedText, {
            status: 200,
            headers: {
              "Content-Encoding": "gzip",
              "Content-Length": "120",
            },
          });
        }) as unknown as typeof fetch,
      },
    );
    expect(observedHeaders.acceptEncoding).toBe("identity");
    expect(new TextDecoder().decode(compressedResBytes)).toBe(uncompressedText);

    // 4. P0 #1 + P1 #4: Integrity metadata (latest.json & SHA256SUMS) NEVER hits third-party mirror,
    //    AND when mirror returns HTTP 200 corrupt/HTML page for the binary, CLI fails over directly to GitHub!
    const goodBin = new TextEncoder().encode("#!/bin/sh\necho 'authentic-v0.4.5'\n");
    const goodSha = computeSha256(goodBin);
    const forgedMirrorHtml = new TextEncoder().encode("<html><body>Mirror blocked</body></html>");
    const targetBinDir = createTempDir("huma-audit-mirror-bin-");
    const targetBinPath = join(targetBinDir, "huma");
    writeFileSync(targetBinPath, "#!/bin/sh\necho '0.2.6'\n");
    chmodSync(targetBinPath, 0o755);

    const requestedUrls: string[] = [];
    const mirrorBase = "https://untrusted-mirror.example.com/gh";
    const { assetName } = detectTargetAsset("darwin", "arm64");
    const canonicalBinUrl = `https://github.com/langchou/huma/releases/download/v0.4.5/${assetName}`;
    const canonicalChecksumsUrl = "https://github.com/langchou/huma/releases/download/v0.4.5/SHA256SUMS";
    const canonicalManifestUrl = "https://github.com/langchou/huma/releases/latest/download/latest.json";

    const updateRes = await performSelfUpdate({
      currentVersion: "0.2.6",
      platform: "darwin",
      arch: "arm64",
      installMethod: "standalone-binary",
      binaryPath: targetBinPath,
      manifestUrl: canonicalManifestUrl,
      mirror: mirrorBase,
      dryRun: true,
      json: true,
      restartServices: false,
      env: {},
      fetchImpl: (async (input: string | URL | Request) => {
        const href = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
        requestedUrls.push(href);

        if (href === canonicalManifestUrl) {
          return Response.json({
            schemaVersion: 1,
            version: "0.4.5",
            tag: "v0.4.5",
            checksumsFile: "SHA256SUMS",
            assets: {
              [assetName]: { url: canonicalBinUrl, size: goodBin.byteLength, sha256: goodSha },
            },
          });
        }
        if (href === canonicalChecksumsUrl) {
          return new Response(`${goodSha}  ${assetName}\n`, { status: 200 });
        }
        if (href === `${mirrorBase}/${canonicalBinUrl}`) {
          // Compromised/broken mirror returns HTTP 200 HTML block page
          return new Response(forgedMirrorHtml, {
            status: 200,
            headers: { "Content-Length": String(forgedMirrorHtml.byteLength) },
          });
        }
        if (href === canonicalBinUrl) {
          return new Response(goodBin, {
            status: 200,
            headers: { "Content-Length": String(goodBin.byteLength) },
          });
        }
        return new Response("Not Found", { status: 404 });
      }) as unknown as typeof fetch,
    });

    expect(updateRes.status).toBe("dry-run");
    expect(updateRes.sha256).toBe(goodSha);
    // Integrity metadata (latest.json and SHA256SUMS) MUST NEVER be requested via mirror!
    expect(requestedUrls.some((u) => u.startsWith(mirrorBase) && u.includes("latest.json"))).toBe(false);
    expect(requestedUrls.some((u) => u.startsWith(mirrorBase) && u.includes("SHA256SUMS"))).toBe(false);
    // Binary tried mirror first, failed SHA-256 verification, and automatically failed over to direct GitHub
    expect(requestedUrls).toContain(`${mirrorBase}/${canonicalBinUrl}`);
    expect(requestedUrls).toContain(canonicalBinUrl);

    // 5. P2 #3: HUMA_LATEST_MANIFEST_URL fallback works and HUMA_RELEASES_MANIFEST_URL takes precedence
    const envManifestCalls: string[] = [];
    const envRelease = await fetchReleaseInfo({
      env: {
        HUMA_LATEST_MANIFEST_URL: "https://github.com/langchou/huma/releases/download/v0.4.6/latest.json",
      },
      fetchImpl: (async (input: string | URL | Request) => {
        const href = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
        envManifestCalls.push(href);
        return Response.json({
          schemaVersion: 1,
          version: "0.4.6",
          tag: "v0.4.6",
          assets: {},
        });
      }) as unknown as typeof fetch,
    });
    expect(envRelease.version).toBe("0.4.6");
    expect(envManifestCalls[0]).toBe("https://github.com/langchou/huma/releases/download/v0.4.6/latest.json");
  });

  test("multi-version recentReleases parsing, aggregation, and Magpie-style CLI What's New output (en & zh-CN)", async () => {
    const recentReleasesFixture = [
      {
        version: "0.3.1",
        tag: "v0.3.1",
        date: "2026-12-09",
        notesByLocale: {
          en: "### Features\n- Future version above target",
          "zh-CN": "### 新功能\n- 超出目标版本的未来发布",
        },
      },
      {
        version: "0.3.0",
        tag: "v0.3.0",
        date: "2026-12-02",
        notesByLocale: {
          en: [
            "### Features",
            "- Cross-platform Tauri v2 desktop app (`Huma.app`)",
            "### Security",
            "- Hardened manifest host verification",
          ].join("\n"),
          "zh-CN": [
            "### 新功能",
            "- 全新跨平台 Tauri v2 桌面端（`Huma.app`）",
            "### 安全增强",
            "- 加固清单主机校验",
          ].join("\n"),
        },
      },
      {
        version: "0.2.9",
        tag: "v0.2.9",
        date: "2026-12-02",
        notesByLocale: {
          en: "### Bug Fixes\n- Fixed Range 206 resume offset reset",
          "zh-CN": "### 问题修复\n- 修复 Range 206 续传偏移重置问题",
        },
      },
      {
        version: "0.2.8",
        tag: "v0.2.8",
        date: "2026-12-02",
        notesByLocale: {
          en: "### Improvements\n- Faster session index discovery",
          "zh-CN": "### 改进与优化\n- 加速会话索引发现",
        },
      },
      {
        version: "0.2.7",
        tag: "v0.2.7",
        date: "2026-12-02",
        notesByLocale: {
          en: [
            "### What's New",
            "- **Resilient networking**: Added scutil proxy auto-discovery",
            "- **Security hardening**: Fail-closed SHA256SUMS checks",
            "```sh",
            "- ignored-bullet-in-code-fence",
            "```",
          ].join("\n"),
          "zh-CN": [
            "### 更新内容",
            "- **高可靠网络引擎**：新增 scutil 系统代理自动发现",
            "- **安全加固**：强制失败关闭的 SHA256SUMS 校验",
          ].join("\n"),
        },
      },
      {
        version: "0.2.6",
        tag: "v0.2.6",
        date: "2026-12-02",
        notesByLocale: {
          en: "### What's New\n- **Official Huma bird logo**: Added transparent RGBA emblem",
          "zh-CN": "### 更新内容\n- **全面启用 Huma 专属鸟形 Logo**：新增透明 RGBA 标志",
        },
      },
      {
        version: "0.2.5",
        tag: "v0.2.5",
        date: "2026-12-02",
        notesByLocale: {
          en: "### Features\n- Already installed release (should be excluded)",
          "zh-CN": "### 新功能\n- 当前已安装版本（不应出现）",
        },
      },
    ];

    // 1. parseReleaseManifest preserves recentReleases and ignores malformed entries
    const parsedManifest = parseReleaseManifest(
      {
        schemaVersion: 1,
        version: "0.3.0",
        tag: "v0.3.0",
        name: "Huma v0.3.0",
        publishedAt: "2026-12-02T18:00:00Z",
        notesByLocale: recentReleasesFixture[1]!.notesByLocale,
        assets: {},
        recentReleases: [
          ...recentReleasesFixture,
          { version: "not-a-semver", tag: "bad" },
          { version: "0.3.0", tag: "v0.2.9" },
          null,
        ],
      },
      {
        repo: "langchou/huma",
        manifestUrl: "https://github.com/langchou/huma/releases/latest/download/latest.json",
      },
    );
    expect(parsedManifest.recentReleases?.map((r) => r.tag)).toEqual([
      "v0.3.1",
      "v0.3.0",
      "v0.2.9",
      "v0.2.8",
      "v0.2.7",
      "v0.2.6",
      "v0.2.5",
    ]);

    // 2. Pure aggregateReleaseNotesBetween across 5 releases (v0.2.5 -> v0.3.0) in English
    const aggEn = aggregateReleaseNotesBetween(parsedManifest.recentReleases, "0.2.5", "0.3.0", "en");
    expect(aggEn.stackedCount).toBe(5);
    expect(aggEn.firstNewVersion).toBe("0.2.6");
    expect(aggEn.latestVersion).toBe("0.3.0");
    expect(aggEn.versionSpan).toBe("v0.2.6 - v0.3.0");
    expect(aggEn.sections.map((s) => s.title)).toEqual([
      "Features",
      "Improvements",
      "Bug Fixes",
      "Security",
    ]);
    const featuresEn = aggEn.sections.find((s) => s.key === "features")!;
    expect(featuresEn.items.map((i) => i.tag)).toEqual(["v0.3.0", "v0.2.6"]);
    const improvementsEn = aggEn.sections.find((s) => s.key === "improvements")!;
    expect(improvementsEn.items.map((i) => i.tag)).toEqual(["v0.2.8", "v0.2.7"]);
    const fixesEn = aggEn.sections.find((s) => s.key === "fixes")!;
    expect(fixesEn.items.map((i) => i.tag)).toEqual(["v0.2.9"]);
    const securityEn = aggEn.sections.find((s) => s.key === "security")!;
    expect(securityEn.items.map((i) => i.tag)).toEqual(["v0.3.0", "v0.2.7"]);
    const allEnText = aggEn.sections.flatMap((s) => s.items.map((i) => i.text)).join("\n");
    expect(allEnText).not.toContain("Future version above target");
    expect(allEnText).not.toContain("Already installed release");
    expect(allEnText).not.toContain("ignored-bullet-in-code-fence");

    // 3. Pure aggregateReleaseNotesBetween in zh-CN
    const aggZh = aggregateReleaseNotesBetween(parsedManifest.recentReleases, "0.2.5", "0.3.0", "zh-CN");
    expect(aggZh.stackedCount).toBe(5);
    expect(aggZh.versionSpan).toBe("v0.2.6 – v0.3.0");
    expect(aggZh.sections.map((s) => s.title)).toEqual([
      "新功能",
      "改进与优化",
      "问题修复",
      "安全增强",
    ]);
    expect(
      formatMultiVersionWhatsNewHeader({
        currentVersion: "0.2.5",
        targetVersion: "0.3.0",
        stackedCount: aggEn.stackedCount,
        versionSpan: aggEn.versionSpan!,
        locale: "en",
      }),
    ).toContain("v0.2.5 -> v0.3.0 · 5 releases: v0.2.6 - v0.3.0");
    expect(
      formatMultiVersionWhatsNewHeader({
        currentVersion: "0.2.5",
        targetVersion: "0.3.0",
        stackedCount: aggZh.stackedCount,
        versionSpan: aggZh.versionSpan!,
        locale: "zh-CN",
      }),
    ).toContain("5 个版本 · v0.2.6 – v0.3.0");
    const formattedZhBullets = formatAggregatedReleaseNotesForTerminal(aggZh.sections, { locale: "zh-CN" });
    expect(formattedZhBullets).toContain("v0.3.0");
    expect(formattedZhBullets).toContain("v0.2.9");
    expect(formattedZhBullets).toContain("新功能");

    // 4. End-to-end CLI (`huma update --check` and `--json`) against local manifest server
    const multiServer = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch(req) {
        const path = new URL(req.url).pathname;
        if (path === "/latest.json") {
          return Response.json({
            schemaVersion: 1,
            version: "0.3.0",
            tag: "v0.3.0",
            name: "Huma v0.3.0",
            publishedAt: "2026-12-02T18:00:00Z",
            releaseUrl: "https://github.com/langchou/huma/releases/tag/v0.3.0",
            notesByLocale: recentReleasesFixture[1]!.notesByLocale,
            checksumsFile: "SHA256SUMS",
            assets: {},
            recentReleases: recentReleasesFixture.slice(1),
          });
        }
        return new Response("Not Found", { status: 404 });
      },
    });

    try {
      const humaHome = createTempDir("huma-multi-whatsnew-");
      const manifestUrl = `http://127.0.0.1:${multiServer.port}/latest.json`;

      const enCli = await runHuma(["update", "--check"], {
        humaHome,
        env: {
          HUMA_LANG: "en",
          HUMA_CURRENT_VERSION: "0.2.5",
          HUMA_RELEASES_MANIFEST_URL: manifestUrl,
        },
      });
      expect(enCli.exitCode).toBe(0);
      expect(enCli.stdout).toContain("v0.2.5 -> v0.3.0 · 5 releases: v0.2.6 - v0.3.0");
      expect(enCli.stdout).toContain("Features (2)");
      expect(enCli.stdout).toContain("Bug Fixes (1)");
      expect(enCli.stdout).toContain("v0.2.9");
      expect(enCli.stdout).toContain("v0.2.6");

      const zhCli = await runHuma(["update", "--check"], {
        humaHome,
        env: {
          HUMA_LANG: "zh-CN",
          HUMA_CURRENT_VERSION: "0.2.5",
          HUMA_RELEASES_MANIFEST_URL: manifestUrl,
        },
      });
      expect(zhCli.exitCode).toBe(0);
      expect(zhCli.stdout).toContain("5 个版本 · v0.2.6 – v0.3.0");
      expect(zhCli.stdout).toContain("新功能 (2)");
      expect(zhCli.stdout).toContain("问题修复 (1)");
      expect(zhCli.stdout).toContain("安全增强 (2)");

      const jsonCli = await runHuma(["update", "--check", "--json"], {
        humaHome,
        env: {
          HUMA_LANG: "en",
          HUMA_CURRENT_VERSION: "0.2.5",
          HUMA_RELEASES_MANIFEST_URL: manifestUrl,
        },
      });
      expect(jsonCli.exitCode).toBe(0);
      const parsedJson = JSON.parse(jsonCli.stdout);
      expect(parsedJson.stackedCount).toBe(5);
      expect(parsedJson.firstNewVersion).toBe("0.2.6");
      expect(parsedJson.versionSpan).toBe("v0.2.6 - v0.3.0");
      expect(parsedJson.aggregatedSections).toHaveLength(4);

      // Single-version upgrade (0.2.9 -> 0.3.0) keeps standard single-version header
      const singleRes = await performSelfUpdate({
        checkOnly: true,
        humaHome,
        currentVersion: "0.2.9",
        manifestUrl,
        locale: "en",
        env: {},
      });
      expect(singleRes.stackedCount).toBe(1);
      expect(singleRes.versionSpan).toBe("v0.3.0");
      expect(singleRes.aggregatedSections).toBeUndefined();
      const singleText = formatSelfUpdateOutput(singleRes, "en");
      expect(singleText).toContain("What's New in v0.3.0:");
      expect(singleText).not.toContain("releases:");
    } finally {
      multiServer.stop(true);
    }
  });
});
