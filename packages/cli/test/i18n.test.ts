import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  formatBidirectionalSyncOutput,
  formatBranchesOutput,
  formatCheckoutOutput,
  formatDaemonStatusOutput,
  formatDiffOutput,
  formatLogOutput,
  formatRemotesOutput,
  formatSessionsOutput,
  formatStatusOutput,
  formatSyncResultOutput,
} from "../src/format.ts";
import {
  createTranslator,
  extractLocalizedReleaseNotes,
  getLocale,
  type MessageKey,
  messages,
  normalizeLocale,
  resolveLocale,
  resolveLocaleWithSource,
  setLocale,
  t,
} from "../src/i18n.ts";

const CLI_ENTRY = resolve(import.meta.dir, "../src/index.ts");
const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function runHuma(
  args: string[],
  options: {
    humaHome: string;
    harnessHome: string;
    cwd: string;
    env?: Record<string, string | undefined>;
  },
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
  const cleanEnv: Record<string, string | undefined> = { ...process.env };
  delete cleanEnv.HUMA_LANG;
  delete cleanEnv.LC_ALL;
  delete cleanEnv.LC_MESSAGES;
  delete cleanEnv.LANG;

  const mergedEnv: Record<string, string> = {};
  for (const [k, v] of Object.entries({
    ...cleanEnv,
    HUMA_HOME: options.humaHome,
    HUMA_HARNESS_HOME: options.harnessHome,
    NO_COLOR: "1",
    ...(options.env ?? {}),
  })) {
    if (v !== undefined) {
      mergedEnv[k] = v;
    }
  }

  const proc = Bun.spawn(["bun", "run", CLI_ENTRY, ...args], {
    cwd: options.cwd,
    stdout: "pipe",
    stderr: "pipe",
    env: mergedEnv,
  });

  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

afterEach(() => {
  setLocale("en");
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("CLI i18n core helpers", () => {
  test("normalizeLocale maps Chinese, English, and POSIX variants accurately", () => {
    for (const zhVariant of [
      "zh",
      "zh-CN",
      "zh_CN",
      "zh-Hans",
      "zh-Hans-CN",
      "zh-SG",
      "zh-CN.UTF-8",
      "zh_CN.UTF-8",
      "zh_CN.utf8",
      "  ZH_cn  ",
    ]) {
      expect(normalizeLocale(zhVariant)).toBe("zh-CN");
    }

    for (const enVariant of [
      "en",
      "en-US",
      "en_US.UTF-8",
      "en-GB",
      "C",
      "C.UTF-8",
      "POSIX",
      "POSIX.UTF-8",
      "  en_US.utf8@euro ",
    ]) {
      expect(normalizeLocale(enVariant)).toBe("en");
    }

    for (const unsupported of [undefined, null, "", "   ", "fr", "fr_FR.UTF-8", "ja-JP", "de"]) {
      expect(normalizeLocale(unsupported)).toBeNull();
    }
  });

  test("resolveLocale enforces exact priority: --lang > HUMA_LANG > config.language > system > en", () => {
    // 1. Explicit flag beats everything
    expect(
      resolveLocaleWithSource({
        flag: "en",
        configLang: "zh-CN",
        env: { HUMA_LANG: "zh-CN", LC_ALL: "zh_CN.UTF-8", LANG: "zh_CN.UTF-8" },
        intlLocale: "zh-CN",
      }),
    ).toEqual({ locale: "en", source: "flag" });

    expect(
      resolveLocaleWithSource({
        flag: "zh",
        configLang: "en",
        env: { HUMA_LANG: "en", LANG: "en_US.UTF-8" },
        intlLocale: "en-US",
      }),
    ).toEqual({ locale: "zh-CN", source: "flag" });

    // 2. HUMA_LANG beats config.language & system locale
    expect(
      resolveLocaleWithSource({
        configLang: "en",
        env: { HUMA_LANG: "zh-CN", LC_ALL: "en_US.UTF-8", LANG: "en_US.UTF-8" },
        intlLocale: "en-US",
      }),
    ).toEqual({ locale: "zh-CN", source: "env" });

    // 3. Saved config.language beats system locale
    expect(
      resolveLocaleWithSource({
        configLang: "zh-CN",
        env: { LC_ALL: "en_US.UTF-8", LANG: "en_US.UTF-8" },
        intlLocale: "en-US",
      }),
    ).toEqual({ locale: "zh-CN", source: "config" });

    expect(
      resolveLocaleWithSource({
        configLang: "en",
        env: { LC_ALL: "zh_CN.UTF-8", LANG: "zh_CN.UTF-8" },
        intlLocale: "zh-CN",
      }),
    ).toEqual({ locale: "en", source: "config" });

    // 4. System locale precedence: LC_ALL > LC_MESSAGES > LANG > Intl
    expect(
      resolveLocaleWithSource({
        env: { LC_ALL: "zh_CN.UTF-8", LC_MESSAGES: "en_US.UTF-8", LANG: "en_US.UTF-8" },
        intlLocale: "en-US",
      }),
    ).toEqual({ locale: "zh-CN", source: "system" });

    expect(
      resolveLocaleWithSource({
        env: { LC_ALL: "C", LANG: "zh_CN.UTF-8" },
        intlLocale: "zh-CN",
      }),
    ).toEqual({ locale: "en", source: "system" });

    expect(
      resolveLocaleWithSource({
        env: { LC_ALL: "", LC_MESSAGES: "zh_CN.UTF-8", LANG: "en_US.UTF-8" },
        intlLocale: "en-US",
      }),
    ).toEqual({ locale: "zh-CN", source: "system" });

    expect(
      resolveLocaleWithSource({
        env: { LANG: "zh_CN.UTF-8" },
        intlLocale: "en-US",
      }),
    ).toEqual({ locale: "zh-CN", source: "system" });

    // Unsupported higher-priority POSIX locale falls back to "en" instead of leaking lower vars
    expect(
      resolveLocaleWithSource({
        env: { LC_ALL: "fr_FR.UTF-8", LANG: "zh_CN.UTF-8" },
        intlLocale: "zh-CN",
      }),
    ).toEqual({ locale: "en", source: "default" });

    // Intl fallback when LC_ALL / LC_MESSAGES / LANG are unset
    expect(
      resolveLocaleWithSource({
        env: {},
        intlLocale: "zh-Hans-CN",
      }),
    ).toEqual({ locale: "zh-CN", source: "system" });

    // 5. Fallback to "en" when nothing matches
    expect(
      resolveLocale({
        env: {},
        intlLocale: "ja-JP",
      }),
    ).toBe("en");
  });

  test("catalog has 100% key and placeholder parity between en and zh-CN, including update & banner keys", () => {
    const enKeys = Object.keys(messages.en).sort() as MessageKey[];
    const zhKeys = Object.keys(messages["zh-CN"]).sort() as MessageKey[];
    expect(zhKeys).toEqual(enKeys);

    const extractPlaceholders = (template: string): string[] =>
      [...template.matchAll(/\{\{(\w+)\}\}/g)].map((m) => m[1]!).sort();

    for (const key of enKeys) {
      expect(messages.en[key].trim().length).toBeGreaterThan(0);
      expect(messages["zh-CN"][key].trim().length).toBeGreaterThan(0);
      expect(extractPlaceholders(messages["zh-CN"][key])).toEqual(
        extractPlaceholders(messages.en[key]),
      );
    }

    // Fail-open checksumSkipped key must not exist (checksums.txt verification is mandatory)
    expect("update.checksumSkipped" in messages.en).toBe(false);
    expect("update.checksumSkipped" in messages["zh-CN"]).toBe(false);

    // Verify active locale helpers and template interpolation on update & reminder banner messages
    expect(getLocale()).toBe("en");
    expect(t("update.banner.available", { current: "0.2.1", latest: "0.3.0" })).toBe(
      "Update available: v0.2.1 -> v0.3.0",
    );
    expect(t("update.banner.whatsNew")).toBe("What's new:");
    expect(t("update.banner.upgradeHint")).toBe(
      'Run "huma update" to upgrade (set HUMA_NO_UPDATE_CHECK=1 to silence)',
    );
    expect(t("update.success", { from: "0.2.1", to: "0.3.0" })).toContain("0.3.0");
    expect(t("update.installMethod.npm", { command: "npm install -g huma-git@0.3.0" })).toContain(
      "npm install -g huma-git@0.3.0",
    );

    setLocale("zh-CN");
    expect(getLocale()).toBe("zh-CN");
    expect(t("update.banner.available", { current: "0.2.1", latest: "0.3.0" })).toBe(
      "发现新版本：v0.2.1 -> v0.3.0",
    );
    expect(t("update.banner.whatsNew")).toBe("更新内容：");
    expect(t("update.banner.upgradeHint")).toContain("HUMA_NO_UPDATE_CHECK=1");
    expect(t("update.checksumVerified", { sha256: "abc123" })).toContain("abc123");
    expect(t("update.error.checksumMismatch", { asset: "huma-darwin-arm64", expected: "aaa", actual: "bbb" })).toContain(
      "SHA-256",
    );

    // Locale-bound translator ignores global activeLocale
    const enTr = createTranslator("en");
    expect(enTr("update.upToDate", { current: "0.3.0" })).toBe("Already up to date (v0.3.0).");
  });

  test("extractLocalizedReleaseNotes extracts bilingual comment blocks, bilingual headings, and falls back for monolingual bodies", () => {
    // 1. HTML comment markers (with CRLF)
    const commentBody = [
      "<!-- lang:en -->",
      "- Added zero-dependency CLI i18n (`en` & `zh-CN`)",
      "- Added `huma update` self-updater with SHA-256 verification",
      "<!-- /lang:en -->",
      "",
      "<!-- lang:zh-CN -->",
      "- 新增零依赖 CLI 多语言支持（英文与简体中文）",
      "- 新增 `huma update` 自更新命令并内置 SHA-256 校验",
      "<!-- /lang:zh-CN -->",
    ].join("\r\n");

    const enFromComments = extractLocalizedReleaseNotes(commentBody, "en");
    expect(enFromComments).toContain("Added zero-dependency CLI i18n");
    expect(enFromComments).not.toContain("新增零依赖");

    const zhFromComments = extractLocalizedReleaseNotes(commentBody, "zh-CN");
    expect(zhFromComments).toContain("新增零依赖 CLI 多语言支持");
    expect(zhFromComments).not.toContain("Added zero-dependency");

    // 2. Bilingual headings (`## What's New` + `## 中文更新说明`, including subsections & dividers)
    const headingBody = [
      "## What's New",
      "- Support `huma update` with release notes",
      "",
      "### Bug Fixes",
      "- Fixed R2 bucket detection",
      "",
      "---",
      "",
      "## 中文更新说明",
      "- 支持 `huma update` 并展示每次更新内容",
      "",
      "### 问题修复",
      "- 修复 R2 存储桶检测逻辑",
    ].join("\n");

    const enFromHeadings = extractLocalizedReleaseNotes(headingBody, "en");
    expect(enFromHeadings).toContain("Support `huma update`");
    expect(enFromHeadings).toContain("Fixed R2 bucket detection");
    expect(enFromHeadings).not.toContain("修复 R2 存储桶检测逻辑");
    expect(enFromHeadings).not.toContain("---");

    const zhFromHeadings = extractLocalizedReleaseNotes(headingBody, "zh-CN");
    expect(zhFromHeadings).toContain("支持 `huma update`");
    expect(zhFromHeadings).toContain("修复 R2 存储桶检测逻辑");
    expect(zhFromHeadings).not.toContain("Fixed R2 bucket detection");

    // 3. Monolingual English release body (must NOT truncate sibling headings!)
    const monoEnBody = [
      "## What's New",
      "- Added AES-256-GCM encryption",
      "",
      "## Bug Fixes",
      "- Fixed WebDAV MKCOL retry",
    ].join("\n");

    expect(extractLocalizedReleaseNotes(monoEnBody, "en")).toBe(monoEnBody);
    expect(extractLocalizedReleaseNotes(monoEnBody, "zh-CN")).toBe(monoEnBody);

    // 4. Headings inside fenced code blocks are ignored
    const codeFenceBody = [
      "## What's New",
      "- Documented bilingual release format:",
      "```markdown",
      "## 中文更新说明",
      "- 示例",
      "```",
    ].join("\n");
    expect(extractLocalizedReleaseNotes(codeFenceBody, "zh-CN")).toBe(codeFenceBody);

    // 5. Empty body
    expect(extractLocalizedReleaseNotes("   \n  ", "zh-CN")).toBe("");
  });

  test("formatters render natural English and zh-CN outputs across status, list, remotes, sync, checkout, daemon, log, diff, and branches", () => {
    const statusFixture = {
      humaHome: "/tmp/huma",
      deviceId: "mac-pro",
      branch: "main",
      headCommit: "1234567890abcdef",
      headShortSha: "1234567",
      isClean: true,
      currentProject: {
        fingerprint: "demo-1234",
        name: "demo",
        kind: "git" as const,
        rootPath: "/tmp/demo",
        gitRootCommit: "abcdef",
        gitRemoteUrl: "github.com/acme/demo",
        rawGitRemoteUrl: "https://github.com/acme/demo.git",
        codeBranch: "main",
        codeCommitSha: "1234567890",
      },
      currentProjectRegistered: true,
      currentProjectSessions: 2,
      totalProjects: 3,
      totalSessions: 5,
      pending: { totalFiles: 0, byProject: {}, otherFiles: [] },
      detectedHarnesses: {
        antigravity: { detected: true, enabled: true, dataDir: "/tmp/agy" },
      },
    };

    const statusEn = formatStatusOutput(statusFixture, false, undefined, "en");
    const statusZh = formatStatusOutput(statusFixture, false, undefined, "zh-CN");
    expect(statusEn).toContain("Working tree clean");
    expect(statusEn).toContain("Project:");
    expect(statusZh).toContain("工作区干净");
    expect(statusZh).toContain("当前分支");
    expect(statusZh).toContain("已检测到");

    expect(formatSessionsOutput([], [], undefined, "en")).toContain("No sessions recorded");
    expect(formatSessionsOutput([], [], undefined, "zh-CN")).toContain("暂未记录或发现任何会话");

    const remotesFixture = [
      {
        name: "origin",
        kind: "cf-r2" as const,
        url: "cf-r2://huma-storage",
        isDefault: true,
        hasStoredCredentials: true,
        hasEncryptionPassphrase: true,
        updatedAt: "2026-12-01T00:00:00Z",
      },
    ];
    expect(formatRemotesOutput([], "zh-CN")).toContain("尚未配置任何存储远端");
    expect(formatRemotesOutput(remotesFixture, "en")).toContain("(encrypted)");
    expect(formatRemotesOutput(remotesFixture, "zh-CN")).toContain("(已加密)");
    expect(formatRemotesOutput(remotesFixture, "zh-CN")).toContain("(已保存凭据)");

    const syncResFixture = {
      remoteName: "origin",
      transportKind: "cf-r2" as const,
      branch: "main",
      localCommit: "1234567890abcdef",
      remoteCommit: "1234567890abcdef",
      updated: true,
      diverged: false,
      encrypted: true,
      blobsUploaded: 2,
      manifestGeneration: 3,
    };
    expect(formatSyncResultOutput("Push", syncResFixture, "en")).toContain("blobs up: 2");
    expect(formatSyncResultOutput("Push", syncResFixture, "zh-CN")).toContain("推送");
    expect(formatSyncResultOutput("Push", syncResFixture, "zh-CN")).toContain("已加密");
    expect(formatSyncResultOutput("Push", syncResFixture, "zh-CN")).toContain("上传产物块：2");

    const bidirOutZh = formatBidirectionalSyncOutput(
      {
        remoteName: "origin",
        transportKind: "cf-r2" as const,
        branch: "main",
        diverged: true,
        deviceBranchCreated: "device/mac-pro/main",
        pull: { ...syncResFixture, updated: false, diverged: true },
        push: { ...syncResFixture, diverged: true, deviceBranchCreated: "device/mac-pro/main" },
      },
      "zh-CN",
    );
    expect(bidirOutZh).toContain("分支出现分叉");
    expect(bidirOutZh).toContain("设备分支：");

    const branchSwitchZh = formatCheckoutOutput(
      {
        kind: "branch_switched",
        branch: {
          name: "main",
          commitSha: "1234567890",
          shortSha: "1234567",
          isCurrent: true,
          committedAt: "2026-12-01T00:00:00Z",
          subject: "init",
        },
        sessionsOnBranch: 3,
      },
      "zh-CN",
    );
    expect(branchSwitchZh).toContain("已切换至分支");
    expect(branchSwitchZh).toContain("3 个可见会话");

    expect(formatBranchesOutput([], "zh-CN")).toContain("暂无分支");
    expect(formatLogOutput([], false, "zh-CN")).toContain("暂无提交记录");

    const daemonZh = formatDaemonStatusOutput(
      {
        running: false,
        pid: null,
        logPath: "/tmp/daemon.log",
        state: null,
        stalePidCleaned: false,
      },
      "zh-CN",
    );
    expect(daemonZh).toContain("已停止");
    expect(daemonZh).toContain("日志文件：");

    const diffZh = formatDiffOutput(
      {
        refA: "HEAD",
        refB: "WORKTREE",
        mergeBase: null,
        hasChanges: false,
        totalFilesChanged: 0,
        projects: [],
        otherFiles: [],
        rawDiff: "",
      },
      false,
      "zh-CN",
    );
    expect(diffZh).toContain("没有会话差异");
  });
});

describe("huma CLI i18n end-to-end", () => {
  test("supports --lang flag, HUMA_LANG env, LANG auto-detect, persisted config.language, and preserves --json schemas", async () => {
    const humaHome = createTempDir("huma-i18n-home-");
    const harnessHome = createTempDir("huma-i18n-harness-");
    const projectDir = createTempDir("huma-i18n-proj-");
    writeFileSync(join(projectDir, "README.md"), "# i18n test\n");
    const baseCtx = { humaHome, harnessHome, cwd: projectDir };

    // 1. init with --lang zh-CN renders Chinese while keeping JSON/config backward compatible
    const initZh = await runHuma(["--lang", "zh-CN", "init", "--device-id", "mac-i18n"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8" },
    });
    expect(initZh.exitCode).toBe(0);
    expect(initZh.stdout).toContain("已初始化 huma 会话仓库");
    expect(initZh.stdout).toContain("扫描到的 AI Harness");

    // Existing config omits `language` until explicitly persisted
    const rawCfgAfterInit = JSON.parse(readFileSync(join(humaHome, "config.json"), "utf-8"));
    expect(rawCfgAfterInit.language).toBeUndefined();

    // 2. status / list / remote list render English under LANG=en_US.UTF-8
    const statusEn = await runHuma(["status"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8" },
    });
    expect(statusEn.exitCode).toBe(0);
    expect(statusEn.stdout).toContain("Working tree clean");

    const listEn = await runHuma(["list"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8" },
    });
    expect(listEn.exitCode).toBe(0);
    expect(listEn.stdout).toContain("No sessions recorded or discovered yet.");

    const remotesEn = await runHuma(["remote", "list"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8" },
    });
    expect(remotesEn.exitCode).toBe(0);
    expect(remotesEn.stdout).toContain("No remotes configured.");

    // 3. Automatic system locale detection via LANG=zh_CN.UTF-8
    const statusAutoZh = await runHuma(["status"], {
      ...baseCtx,
      env: { LANG: "zh_CN.UTF-8" },
    });
    expect(statusAutoZh.exitCode).toBe(0);
    expect(statusAutoZh.stdout).toContain("工作区干净");
    expect(statusAutoZh.stdout).toContain("当前分支");

    // 4. HUMA_LANG overrides system LANG
    const listEnvZh = await runHuma(["list"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8", HUMA_LANG: "zh-CN" },
    });
    expect(listEnvZh.exitCode).toBe(0);
    expect(listEnvZh.stdout).toContain("暂未记录或发现任何会话");

    // 5. --lang flag overrides HUMA_LANG and system LANG
    const remotesFlagEn = await runHuma(["--lang", "en", "remote", "list"], {
      ...baseCtx,
      env: { LANG: "zh_CN.UTF-8", HUMA_LANG: "zh-CN" },
    });
    expect(remotesFlagEn.exitCode).toBe(0);
    expect(remotesFlagEn.stdout).toContain("No remotes configured.");

    // 6. Persisted language via `huma lang zh-CN` overrides LANG=en_US.UTF-8
    const setZh = await runHuma(["lang", "zh-CN"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8" },
    });
    expect(setZh.exitCode).toBe(0);
    expect(setZh.stdout).toContain("已保存 CLI 显示语言：zh-CN");

    const cfgWithZh = JSON.parse(readFileSync(join(humaHome, "config.json"), "utf-8"));
    expect(cfgWithZh.language).toBe("zh-CN");

    const statusFromCfg = await runHuma(["status"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8" },
    });
    expect(statusFromCfg.exitCode).toBe(0);
    expect(statusFromCfg.stdout).toContain("工作区干净");

    const langShowJson = await runHuma(["lang", "--json"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8" },
    });
    expect(langShowJson.exitCode).toBe(0);
    expect(JSON.parse(langShowJson.stdout)).toEqual({
      locale: "zh-CN",
      source: "config",
      savedLanguage: "zh-CN",
      supported: ["en", "zh-CN"],
    });

    // 7. `huma config lang en` updates persisted language and overrides LANG=zh_CN.UTF-8
    const setEnViaConfig = await runHuma(["config", "lang", "en"], {
      ...baseCtx,
      env: { LANG: "zh_CN.UTF-8" },
    });
    expect(setEnViaConfig.exitCode).toBe(0);
    expect(setEnViaConfig.stdout).toContain("Saved CLI display language: en");

    const statusCfgEn = await runHuma(["status"], {
      ...baseCtx,
      env: { LANG: "zh_CN.UTF-8" },
    });
    expect(statusCfgEn.exitCode).toBe(0);
    expect(statusCfgEn.stdout).toContain("Working tree clean");

    // 8. `huma lang auto` clears saved language preference back to system auto-detect
    const resetRes = await runHuma(["lang", "auto"], {
      ...baseCtx,
      env: { LANG: "zh_CN.UTF-8" },
    });
    expect(resetRes.exitCode).toBe(0);
    expect(resetRes.stdout).toContain("自动检测");

    const cfgAfterReset = JSON.parse(readFileSync(join(humaHome, "config.json"), "utf-8"));
    expect(cfgAfterReset.language).toBeUndefined();

    // 9. `--json` schemas stay completely stable across locales
    const statusJsonEn = await runHuma(["--lang", "en", "status", "--json"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8" },
    });
    const statusJsonZh = await runHuma(["--lang", "zh-CN", "status", "--json"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8" },
    });
    expect(statusJsonEn.exitCode).toBe(0);
    expect(statusJsonZh.exitCode).toBe(0);
    expect(JSON.parse(statusJsonZh.stdout)).toEqual(JSON.parse(statusJsonEn.stdout));

    // 10. Invalid `--lang` fails cleanly with clear error
    const badLang = await runHuma(["--lang", "fr", "status"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8" },
    });
    expect(badLang.exitCode).not.toBe(0);
    expect(badLang.stderr).toContain('Unsupported language "fr"');

    // 11. `--help` respects `--lang zh-CN`
    const helpZh = await runHuma(["--lang", "zh-CN", "--help"], {
      ...baseCtx,
      env: { LANG: "en_US.UTF-8" },
    });
    expect(helpZh.exitCode).toBe(0);
    expect(helpZh.stdout).toContain("版本控制工具");
    expect(helpZh.stdout).toContain("--lang");
  }, 20_000);
});
