import { afterEach, describe, expect, test } from "bun:test";
import { randomBytes } from "node:crypto";
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { CLOUDFLARE_R2_FREE_STORAGE_BYTES, CLOUDFLARE_R2_SAFE_CAP_BYTES, HumaRepository } from "@huma/core";

const CLI_ENTRY = resolve(import.meta.dir, "../src/index.ts");
const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

function createMockWranglerScript(rootDir: string): { scriptPath: string; bucketsDir: string } {
  const scriptPath = join(rootDir, "mock-wrangler.mjs");
  const stateDir = join(rootDir, "cf-state");
  const bucketsDir = join(stateDir, "buckets");
  mkdirSync(join(bucketsDir, "quota-cli-bucket"), { recursive: true });
  writeFileSync(join(stateDir, ".authed"), "ok\n");

  const script = `#!/usr/bin/env bun
import { copyFileSync, existsSync, mkdirSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const STATE = ${JSON.stringify(stateDir)};
const AUTH_FILE = join(STATE, ".authed");
const BUCKETS_DIR = ${JSON.stringify(bucketsDir)};
mkdirSync(BUCKETS_DIR, { recursive: true });

const args = process.argv.slice(2);
const cmd = args[0];

if (cmd === "whoami") {
  if (!existsSync(AUTH_FILE)) {
    console.log("You are not authenticated.");
    process.exit(1);
  }
  console.log("You are logged in with an OAuth Token.");
  process.exit(0);
}

if (cmd === "r2" && args[1] === "bucket" && args[2] === "list") {
  for (const name of readdirSync(BUCKETS_DIR)) console.log(\`name: \${name}\`);
  process.exit(0);
}

if (cmd === "r2" && args[1] === "object") {
  const action = args[2];
  const spec = args[3];
  const slash = spec.indexOf("/");
  const bucket = spec.slice(0, slash);
  const key = spec.slice(slash + 1);
  const objPath = join(BUCKETS_DIR, bucket, key);
  const fileFlagIdx = args.indexOf("--file");
  const filePath = fileFlagIdx !== -1 ? args[fileFlagIdx + 1] : null;

  if (action === "put") {
    mkdirSync(dirname(objPath), { recursive: true });
    copyFileSync(filePath, objPath);
    console.log(\`Uploading \${key}\`);
    process.exit(0);
  }
  if (action === "get") {
    if (!existsSync(objPath)) {
      console.error("The specified key does not exist (code: 10007).");
      process.exit(1);
    }
    mkdirSync(dirname(filePath), { recursive: true });
    copyFileSync(objPath, filePath);
    console.log(\`Downloading \${key}\`);
    process.exit(0);
  }
  if (action === "delete") {
    rmSync(objPath, { force: true });
    process.exit(0);
  }
}

console.error("Unsupported mock wrangler args:", args.join(" "));
process.exit(1);
`;

  writeFileSync(scriptPath, script, "utf-8");
  chmodSync(scriptPath, 0o755);
  return { scriptPath, bucketsDir };
}

async function runCli(
  args: string[],
  options: {
    humaHome: string;
    harnessHome: string;
    cwd: string;
    wranglerBin: string;
    lang?: "en" | "zh-CN";
  },
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
  const cleanEnv: Record<string, string | undefined> = { ...process.env };
  delete cleanEnv.HUMA_LANG;
  delete cleanEnv.LC_ALL;
  delete cleanEnv.LC_MESSAGES;
  delete cleanEnv.LANG;
  delete cleanEnv.HUMA_PASSPHRASE;
  delete cleanEnv.HUMA_ENCRYPTION_KEY;

  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries({
    ...cleanEnv,
    HUMA_HOME: options.humaHome,
    HUMA_HARNESS_HOME: options.harnessHome,
    HUMA_WRANGLER_BIN: options.wranglerBin,
    HUMA_NO_UPDATE_CHECK: "1",
    NO_COLOR: "1",
    ...(options.lang ? { HUMA_LANG: options.lang } : {}),
  })) {
    if (v !== undefined) env[k] = v;
  }

  const proc = Bun.spawn(["bun", "run", CLI_ENTRY, ...args], {
    cwd: options.cwd,
    stdout: "pipe",
    stderr: "pipe",
    env,
  });

  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

describe("CLI remote quota & remote rotate commands (en & zh-CN)", () => {
  test("huma remote quota, quota set --preset r2-free, and remote rotate --dry-run / apply work in --json, en, and zh-CN", async () => {
    const root = createTempDir("huma-cli-quota-");
    const humaHome = join(root, "huma-home");
    const harnessHome = join(root, "harness-home");
    const projectDir = join(root, "project");
    mkdirSync(harnessHome, { recursive: true });
    mkdirSync(projectDir, { recursive: true });

    const { scriptPath } = createMockWranglerScript(root);
    const cliOpts = { humaHome, harnessHome, cwd: projectDir, wranglerBin: scriptPath };

    // Initialize repo & create session with an orphanable blob + multiple pushes
    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-cli", blobThresholdBytes: 128 });
    const sess = await repo.createSession({
      projectFingerprint: "_global",
      title: "CLI Quota Session",
      slug: "cli-quota-session",
      sourceHarness: "antigravity",
    });

    const addRemoteRes = await runCli(
      ["remote", "add", "origin", "cf-r2://quota-cli-bucket/vault"],
      { ...cliOpts, lang: "en" },
    );
    expect(addRemoteRes.exitCode).toBe(0);

    // Push 1: 12 KB blob that will become orphan
    const art1 = await repo.writeArtifact(
      "_global",
      sess.slug,
      "old.bin",
      new Uint8Array(randomBytes(12 * 1024)),
    );
    await repo.commit({ all: true, message: "Commit 1" });
    expect((await runCli(["push", "origin"], { ...cliOpts, lang: "en" })).exitCode).toBe(0);

    // Push 2: remove old.bin -> add active.bin (5 KB)
    rmSync(join(repo.paths.repoDir, art1.repoRelPath), { force: true });
    await repo.writeArtifact(
      "_global",
      sess.slug,
      "active.bin",
      new Uint8Array(randomBytes(5 * 1024)),
    );
    await repo.commit({ all: true, message: "Commit 2" });
    expect((await runCli(["push", "origin"], { ...cliOpts, lang: "en" })).exitCode).toBe(0);

    // Push 3: checkpoint -> creates a full bundle (baseSha: null), superseding the 2 earlier bundles!
    await repo.appendTurn("_global", sess.slug, { role: "user", content: "Turn 3" });
    await repo.checkpoint({ name: "cli-milestone", message: "Commit 3 checkpoint" });
    expect((await runCli(["push", "origin"], { ...cliOpts, lang: "en" })).exitCode).toBe(0);

    // 1. huma remote quota set --preset r2-free --json
    const setR2Res = await runCli(
      ["remote", "quota", "set", "origin", "--preset", "r2-free", "--json"],
      { ...cliOpts, lang: "en" },
    );
    expect(setR2Res.exitCode).toBe(0);
    const setR2Json = JSON.parse(setR2Res.stdout);
    expect(setR2Json.remoteName).toBe("origin");
    expect(setR2Json.policy.preset).toBe("r2-free");
    expect(setR2Json.policy.maxBytes).toBe(CLOUDFLARE_R2_SAFE_CAP_BYTES);
    expect(setR2Json.policy.onExceed).toBe("rotate");
    expect(setR2Json.policy.rotate).toMatchObject({
      compactBundles: true,
      keepRecentBundles: 2,
      pruneOrphanBlobs: true,
      evictOldestBlobs: false,
      targetPercent: 80,
    });

    // Verify persisted in config.json
    const savedConfig = repo.loadConfig();
    expect(savedConfig.remotes.origin?.quota?.maxBytes).toBe(9_500_000_000);
    expect(savedConfig.remotes.origin?.quota?.preset).toBe("r2-free");

    // 2. huma remote quota --json (verifies locked shared JSON contract!)
    const quotaJsonRes = await runCli(["remote", "quota", "origin", "--json"], {
      ...cliOpts,
      lang: "en",
    });
    expect(quotaJsonRes.exitCode).toBe(0);
    const quotaReport = JSON.parse(quotaJsonRes.stdout);
    expect(quotaReport.remoteName).toBe("origin");
    expect(quotaReport.remoteUrl).toBe("cf-r2://quota-cli-bucket/vault");
    expect(quotaReport.kind).toBe("cf-r2");
    expect(quotaReport.supported).toBe(true);
    expect(Date.parse(quotaReport.measuredAt)).not.toBeNaN();
    expect(quotaReport.totalUsedBytes).toBe(
      quotaReport.bundlesBytes + quotaReport.blobsBytes + quotaReport.manifestBytes,
    );
    expect(quotaReport.bundleCount).toBe(3);
    expect(quotaReport.supersededBundleCount).toBe(2);
    expect(quotaReport.blobCount).toBe(2);
    expect(quotaReport.orphanBlobCount).toBe(1);
    expect(quotaReport.reclaimableBytes).toBe(
      quotaReport.supersededBundlesBytes + quotaReport.orphanBlobsBytes,
    );
    expect(quotaReport.freeTier).toMatchObject({
      provider: "cloudflare-r2",
      storageLimitBytes: CLOUDFLARE_R2_FREE_STORAGE_BYTES,
      safeRecommendedCapBytes: CLOUDFLARE_R2_SAFE_CAP_BYTES,
      classALimitMonthly: 1_000_000,
      classBLimitMonthly: 10_000_000,
    });
    expect(quotaReport.policy.preset).toBe("r2-free");
    expect(quotaReport.policy.maxBytes).toBe(9_500_000_000);
    expect(quotaReport.overCap).toBe(false);
    expect(quotaReport.overWarning).toBe(false);

    // 3. Localized human-readable `huma remote quota` in EN & ZH-CN (default remote omitted too!)
    const quotaEn = await runCli(["remote", "quota"], { ...cliOpts, lang: "en" });
    expect(quotaEn.exitCode).toBe(0);
    expect(quotaEn.stdout).toContain("Remote Quota: origin [cf-r2]");
    expect(quotaEn.stdout).toContain("R2 Free Tier:");
    expect(quotaEn.stdout).toContain("10.00 GB");
    expect(quotaEn.stdout).toContain("9.50 GB");
    expect(quotaEn.stdout).toContain("Reclaimable:");

    const quotaZh = await runCli(["remote", "quota", "origin"], { ...cliOpts, lang: "zh-CN" });
    expect(quotaZh.exitCode).toBe(0);
    expect(quotaZh.stdout).toContain("远端配额：origin [cf-r2]");
    expect(quotaZh.stdout).toContain("R2 免费额度：");
    expect(quotaZh.stdout).toContain("可安全回收：");

    // 4. huma remote rotate --dry-run --json + localized text (does NOT mutate remote!)
    const rotateDryJsonRes = await runCli(["remote", "rotate", "origin", "--dry-run", "--json"], {
      ...cliOpts,
      lang: "en",
    });
    expect(rotateDryJsonRes.exitCode).toBe(0);
    const rotateDry = JSON.parse(rotateDryJsonRes.stdout);
    expect(rotateDry.remoteName).toBe("origin");
    expect(rotateDry.dryRun).toBe(true);
    expect(rotateDry.freedBytes).toBeGreaterThan(12 * 1024);
    expect(rotateDry.bundlesRemoved).toBe(3);
    expect(rotateDry.orphanBlobsRemoved).toBe(1);
    expect(rotateDry.evictedBlobsRemoved).toBe(0);
    expect(rotateDry.skippedUnfetchedRefs).toEqual([]);
    expect(rotateDry.quotaAfter.orphanBlobCount).toBe(0);
    expect(rotateDry.quotaAfter.supersededBundleCount).toBe(0);

    const rotateDryEn = await runCli(["remote", "rotate", "--dry-run"], {
      ...cliOpts,
      lang: "en",
    });
    expect(rotateDryEn.exitCode).toBe(0);
    expect(rotateDryEn.stdout).toContain("Dry run — Remote Storage Rotation: origin");

    const rotateDryZh = await runCli(["remote", "rotate", "--dry-run"], {
      ...cliOpts,
      lang: "zh-CN",
    });
    expect(rotateDryZh.exitCode).toBe(0);
    expect(rotateDryZh.stdout).toContain("演练模式 — 远端存储轮换：origin");

    // Confirm remote was untouched by dry-run
    const afterDryQuota = JSON.parse(
      (await runCli(["remote", "quota", "--json"], { ...cliOpts, lang: "en" })).stdout,
    );
    expect(afterDryQuota.orphanBlobCount).toBe(1);
    expect(afterDryQuota.bundleCount).toBe(3);

    // 5. Real `huma remote rotate --json` compacts bundles & prunes orphan blob!
    const rotateRealRes = await runCli(["remote", "rotate", "origin", "--json"], {
      ...cliOpts,
      lang: "en",
    });
    expect(rotateRealRes.exitCode).toBe(0);
    const rotateReal = JSON.parse(rotateRealRes.stdout);
    expect(rotateReal.dryRun).toBe(false);
    expect(rotateReal.bundlesRemoved).toBe(3);
    expect(rotateReal.orphanBlobsRemoved).toBe(1);
    expect(rotateReal.compactedBundleKey).toBeTruthy();
    expect(rotateReal.quotaAfter.bundleCount).toBe(1);
    expect(rotateReal.quotaAfter.orphanBlobCount).toBe(0);
    expect(rotateReal.quotaAfter.reclaimableBytes).toBe(0);

    // 6. Custom quota flags + tri-state flag preservation + unlimited + invalid option rejection
    const customSetRes = await runCli(
      [
        "remote",
        "quota",
        "set",
        "origin",
        "--max-mb",
        "250",
        "--warn-percent",
        "75",
        "--on-exceed",
        "block",
        "--no-compact-bundles",
        "--keep-bundles",
        "4",
        "--no-prune-orphans",
        "--evict-oldest-blobs",
        "--max-age-days",
        "30",
        "--target-percent",
        "65",
        "--json",
      ],
      { ...cliOpts, lang: "en" },
    );
    expect(customSetRes.exitCode).toBe(0);
    const customSet = JSON.parse(customSetRes.stdout);
    expect(customSet.resolvedPolicy).toEqual({
      preset: "custom",
      maxBytes: 250_000_000,
      warnPercent: 75,
      onExceed: "block",
      rotate: {
        compactBundles: false,
        keepRecentBundles: 4,
        pruneOrphanBlobs: false,
        evictOldestBlobs: true,
        maxAgeDays: 30,
        targetPercent: 65,
      },
    });

    // Updating only --warn-percent preserves all previously saved boolean/numeric rotate flags!
    const partialSetRes = await runCli(
      ["remote", "quota", "set", "origin", "--warn-percent", "85", "--json"],
      { ...cliOpts, lang: "en" },
    );
    expect(partialSetRes.exitCode).toBe(0);
    const partialSet = JSON.parse(partialSetRes.stdout);
    expect(partialSet.resolvedPolicy.warnPercent).toBe(85);
    expect(partialSet.resolvedPolicy.maxBytes).toBe(250_000_000);
    expect(partialSet.resolvedPolicy.rotate.compactBundles).toBe(false);
    expect(partialSet.resolvedPolicy.rotate.evictOldestBlobs).toBe(true);

    // P0 #2: Explicit --no-evict-oldest-blobs MUST override saved evictOldestBlobs: true policy!
    const tinyCapSetRes = await runCli(
      [
        "remote",
        "quota",
        "set",
        "origin",
        "--max-mb",
        "0.001",
        "--evict-oldest-blobs",
        "--target-percent",
        "20",
        "--json",
      ],
      { ...cliOpts, lang: "en" },
    );
    expect(tinyCapSetRes.exitCode).toBe(0);

    const optOutRotateRes = await runCli(
      [
        "remote",
        "rotate",
        "origin",
        "--no-evict-oldest-blobs",
        "--no-compact-bundles",
        "--no-prune-orphans",
        "--json",
      ],
      { ...cliOpts, lang: "en" },
    );
    expect(optOutRotateRes.exitCode).toBe(0);
    const optOutRotate = JSON.parse(optOutRotateRes.stdout);
    expect(optOutRotate.evictedBlobsRemoved).toBe(0);
    expect(optOutRotate.quotaAfter.blobCount).toBe(1);

    // P1 #1: Fractional --warn-percent and --target-percent MUST be rejected cleanly!
    const floatWarnRes = await runCli(
      ["remote", "quota", "set", "origin", "--warn-percent", "85.5"],
      { ...cliOpts, lang: "en" },
    );
    expect(floatWarnRes.exitCode).not.toBe(0);

    const floatTargetRes = await runCli(
      ["remote", "rotate", "origin", "--dry-run", "--target-percent", "75.5"],
      { ...cliOpts, lang: "en" },
    );
    expect(floatTargetRes.exitCode).not.toBe(0);

    // Conflicting --max-gb and --max-mb fails cleanly
    const conflictRes = await runCli(
      ["remote", "quota", "set", "origin", "--max-gb", "5", "--max-mb", "500"],
      { ...cliOpts, lang: "zh-CN" },
    );
    expect(conflictRes.exitCode).not.toBe(0);
    expect(conflictRes.stderr).toContain("参数冲突");

    // Plain Git remote returns clean { supported: false } without crashing
    const gitRemoteDir = join(root, "git-remote");
    mkdirSync(gitRemoteDir, { recursive: true });
    expect(
      (await runCli(["remote", "add", "git-backup", gitRemoteDir], { ...cliOpts, lang: "en" }))
        .exitCode,
    ).toBe(0);
    const gitQuotaRes = await runCli(["remote", "quota", "git-backup", "--json"], {
      ...cliOpts,
      lang: "en",
    });
    expect(gitQuotaRes.exitCode).toBe(0);
    const gitQuota = JSON.parse(gitQuotaRes.stdout);
    expect(gitQuota.supported).toBe(false);
    expect(gitQuota.kind).toBe("git");
  }, 30_000);
});
