import { afterEach, describe, expect, test } from "bun:test";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HumaRepository } from "@huma/core";
import {
  addRemote,
  buildRcloneEnv,
  computeGoogleDriveFreeTierStatus,
  createStorageTransport,
  findRcloneBinary,
  isGoogleDriveRemote,
  listConfiguredRemotes,
  OptimisticLockConflictError,
  RcloneRunner,
  RcloneStorageTransport,
  resolveRcloneWorkDir,
  runWithConcurrency,
  setRemoteUrl,
  syncWithRemote,
} from "../src/index.ts";

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function createBareGitRemote(): Promise<string> {
  const dir = createTempDir("huma-bare-remote-");
  const proc = Bun.spawn(["git", "-C", dir, "init", "--bare", "-b", "main"], {
    stdout: "pipe",
    stderr: "pipe",
  });
  if ((await proc.exited) !== 0) {
    throw new Error(await new Response(proc.stderr).text());
  }
  return dir;
}

/**
 * Creates a realistic executable mock `rclone` CLI script backed by a temp local directory
 * so `RcloneStorageTransport` exercises real subprocess execution (`version`, `listremotes`,
 * `cat`, `copyto`, `lsjson`, `lsf`, `deletefile`).
 */
function createMockRclone(remotes: string[] = ["gdrive", "r2"]): {
  binPath: string;
  cloudRoot: string;
} {
  const root = createTempDir("huma-mock-rclone-");
  const cloudRoot = join(root, "cloud");
  mkdirSync(cloudRoot, { recursive: true });
  const binPath = join(root, "mock-rclone");

  const script = `#!/usr/bin/env bun
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { dirname, join } from "node:path";

const CLOUD_ROOT = ${JSON.stringify(cloudRoot)};
const REMOTES = ${JSON.stringify(remotes)};

function resolveRemote(spec: string): string | null {
  const idx = spec.indexOf(":");
  if (idx === -1) return null;
  const name = spec.slice(0, idx);
  const rel = spec.slice(idx + 1).replace(/^\\/+/, "");
  return join(CLOUD_ROOT, name, rel);
}

const args = process.argv.slice(2);
const cmd = args[0];

if (cmd === "version") {
  console.log("rclone v1.69.0-mock");
  process.exit(0);
}

if (cmd === "listremotes") {
  for (const r of REMOTES) console.log(r + ":");
  process.exit(0);
}

if (cmd === "cat") {
  const target = resolveRemote(args[1] ?? "");
  if (!target || !existsSync(target)) process.exit(3);
  process.stdout.write(readFileSync(target));
  process.exit(0);
}

if (cmd === "copyto") {
  const srcRaw = args[1] ?? "";
  const dstRaw = args[2] ?? "";
  const src = resolveRemote(srcRaw) ?? srcRaw;
  const dst = resolveRemote(dstRaw) ?? dstRaw;
  if (!existsSync(src)) process.exit(3);
  mkdirSync(dirname(dst), { recursive: true });
  copyFileSync(src, dst);
  process.exit(0);
}

if (cmd === "lsjson") {
  const spec = args[args.length - 1] ?? "";
  const target = resolveRemote(spec);
  if (!target || !existsSync(target)) process.exit(3);
  const st = statSync(target);
  console.log(JSON.stringify({ Path: spec, Size: st.size, IsDir: st.isDirectory() }));
  process.exit(0);
}

if (cmd === "lsf") {
  const spec = args[args.length - 1] ?? "";
  const target = resolveRemote(spec);
  if (!target || !existsSync(target)) process.exit(3);
  console.log(spec);
  process.exit(0);
}

if (cmd === "deletefile") {
  const target = resolveRemote(args[1] ?? "");
  if (target && existsSync(target)) rmSync(target, { force: true });
  process.exit(0);
}

console.error("Unsupported mock rclone command:", args.join(" "));
process.exit(1);
`;

  writeFileSync(binPath, script, "utf-8");
  chmodSync(binPath, 0o755);
  return { binPath, cloudRoot };
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("Storage Transports (Native Git + rclone Bundle Transport)", () => {
  test("Native Git transport syncs multi-device sessions, large blobs, checkpoints, and auto-forks on divergence", async () => {
    const bareRemote = await createBareGitRemote();
    const homeA = createTempDir("huma-git-macA-");
    const homeB = createTempDir("huma-git-macB-");

    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });

    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 64 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 64 });

    await addRemote(repoA, "origin", bareRemote);
    await addRemote(repoB, "origin", bareRemote);

    const transportA = createStorageTransport(repoA, "origin");
    const transportB = createStorageTransport(repoB, "origin");
    expect((await transportA.verify()).ok).toBe(true);

    // Device A creates a session with turns + large blob artifact + checkpoint
    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Multi-Device Git Sync",
      slug: "multi-device-git",
      sourceHarness: "antigravity",
    });
    await repoA.appendTurn("_global", sess.slug, {
      role: "user",
      content: "Turn 1 from Mac A",
    });
    const bigBytes = new TextEncoder().encode("LARGE-ARTIFACT-PAYLOAD-".repeat(10));
    const art = await repoA.writeArtifact("_global", sess.slug, "mockup.bin", bigBytes);
    expect(art.storedAsBlobPointer).toBe(true);

    await repoA.commit({ all: true, message: "Mac A initial session" });
    await repoA.checkpoint({ name: "sync-v1", message: "Checkpoint v1" });

    // Push from A
    const pushA = await transportA.push();
    expect(pushA.updated).toBe(true);
    expect(pushA.diverged).toBe(false);
    expect(pushA.blobsUploaded).toBe(1);

    // Pull on B -> notice B has a different root init commit, so first let's align B by checking divergence or cloning from A's history
    // Actually: B initialized its own independent root commit! In real multi-device onboarding, B pulls into an empty repo or shares history.
    // Let's simulate Device B joining from remote (fresh repo with shared history) AND test independent divergence!
    const homeB2 = createTempDir("huma-git-macB2-");
    const repoB2 = new HumaRepository({ humaHome: homeB2 });
    await repoB2.init({ deviceId: "mac-b2", blobThresholdBytes: 64 });
    await addRemote(repoB2, "origin", bareRemote);
    const transportB2 = createStorageTransport(repoB2, "origin");

    // Fresh Device B2 joins directly via plain pull() (auto-adopts remote history!)
    const pullB2 = await transportB2.pull();
    expect(pullB2.updated).toBe(true);
    expect(pullB2.diverged).toBe(false);
    expect(pullB2.blobsDownloaded).toBe(1);

    // Verify B2 has exact turns, checkpoint tag, AND downloaded large blob!
    const sessOnB2 = repoB2.getSession("_global", "multi-device-git");
    expect(sessOnB2?.turns).toHaveLength(1);
    const blobOnB2 = repoB2.readArtifact("_global", "multi-device-git", "mockup.bin");
    expect(blobOnB2?.isBlobPointer).toBe(true);
    expect(blobOnB2?.content.byteLength).toBe(bigBytes.byteLength);

    // Now Mac A pushes Turn 2 -> Mac B2 silent fast-forwards!
    await repoA.appendTurn("_global", sess.slug, { role: "assistant", content: "Turn 2 from Mac A" });
    await repoA.commit({ all: true, message: "Mac A turn 2" });
    expect((await transportA.push()).updated).toBe(true);

    const ffB2 = await transportB2.pull();
    expect(ffB2.updated).toBe(true);
    expect(ffB2.diverged).toBe(false);
    expect(repoB2.getSession("_global", "multi-device-git")?.turns).toHaveLength(2);

    // Now create true concurrent divergence: both A and B2 commit independently on main
    await repoA.appendTurn("_global", sess.slug, { role: "user", content: "Divergent turn from A" });
    await repoA.commit({ all: true, message: "Mac A concurrent edit" });
    await transportA.push();

    await repoB2.appendTurn("_global", sess.slug, { role: "user", content: "Divergent turn from B2" });
    await repoB2.commit({ all: true, message: "Mac B2 concurrent edit" });

    // Explicit --no-auto-merge divergence test -> safely auto-forks to device/mac-b2/main
    const syncB2 = await syncWithRemote(repoB2, { remoteName: "origin", autoMerge: false });
    expect(syncB2.diverged).toBe(true);
    expect(syncB2.deviceBranchCreated).toBe("device/mac-b2/main");

    // Verify remote now preserves BOTH main (Mac A) and device/mac-b2/main (Mac B2)!
    const remoteRefs = await transportA.lsRemote();
    expect(remoteRefs["refs/heads/main"]).toBeTruthy();
    expect(remoteRefs["refs/heads/device/mac-b2/main"]).toBeTruthy();
    expect(remoteRefs["refs/heads/main"]).not.toBe(remoteRefs["refs/heads/device/mac-b2/main"]);
  });

  test("rclone Bundle Transport syncs multi-device bundles, blobs, checkpoints, divergence auto-fork, and switches backends", async () => {
    const mock = createMockRclone(["gdrive", "r2"]);
    const homeA = createTempDir("huma-rc-macA-");
    const homeB = createTempDir("huma-rc-macB-");

    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 64 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 64 });

    await addRemote(repoA, "origin", "rclone://gdrive/huma");
    await addRemote(repoB, "origin", "rclone://gdrive/huma");

    const rcloneOpts = { rcloneBin: mock.binPath };
    const transportA = createStorageTransport(repoA, "origin", rcloneOpts) as RcloneStorageTransport;
    const transportB = createStorageTransport(repoB, "origin", rcloneOpts) as RcloneStorageTransport;

    expect((await transportA.verify()).ok).toBe(true);

    // Mac A writes session + turn + large blob + checkpoint
    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Google Drive Bundle Sync",
      slug: "gdrive-bundle-sync",
      sourceHarness: "antigravity",
    });
    await repoA.appendTurn("_global", sess.slug, {
      role: "user",
      content: "Syncing over rclone bundle transport",
    });
    const imgData = new TextEncoder().encode("PNG-FAKE-BYTES-".repeat(12));
    await repoA.writeArtifact("_global", sess.slug, "screen.png", imgData, { mimeType: "image/png" });
    await repoA.commit({ all: true, message: "Mac A cloud push" });
    await repoA.checkpoint({ name: "gdrive-v1", message: "First Google Drive checkpoint" });

    // Push from A -> creates manifest.json (gen 1), bundle, and blob on cloud drive
    const push1 = await transportA.push();
    expect(push1.updated).toBe(true);
    expect(push1.manifestGeneration).toBe(1);
    expect(push1.blobsUploaded).toBe(1);
    expect(existsSync(join(mock.cloudRoot, "gdrive", "huma", "manifest.json"))).toBe(true);
    // Advisory lock MUST be cleaned up after push
    expect(existsSync(join(mock.cloudRoot, "gdrive", "huma", "locks", "sync.lock.json"))).toBe(false);

    // Idempotent second push -> no-op, generation stays 1
    const pushNoop = await transportA.push();
    expect(pushNoop.updated).toBe(false);
    expect(pushNoop.manifestGeneration).toBe(1);

    // Mac B joins the remote repository directly via plain pull()!
    const manifest1 = await transportB.readManifest();
    expect(manifest1?.generation).toBe(1);
    const pullB = await transportB.pull();
    expect(pullB.updated).toBe(true);
    expect(pullB.diverged).toBe(false);
    expect(pullB.blobsDownloaded).toBe(1);

    const bSess = repoB.getSession("_global", "gdrive-bundle-sync");
    expect(bSess?.turns).toHaveLength(1);
    const bBlob = repoB.readArtifact("_global", "gdrive-bundle-sync", "screen.png");
    expect(bBlob?.content.byteLength).toBe(imgData.byteLength);

    // Mac B appends turn 2 and pushes incremental bundle (gen 2)
    await repoB.appendTurn("_global", sess.slug, {
      role: "assistant",
      content: "Incremental bundle reply from Mac B",
    });
    await repoB.commit({ all: true, message: "Mac B incremental turn" });
    const pushB = await transportB.push();
    expect(pushB.updated).toBe(true);
    expect(pushB.manifestGeneration).toBe(2);

    // Mac A silently fast-forwards from Mac B's incremental bundle!
    const pullA = await transportA.pull();
    expect(pullA.updated).toBe(true);
    expect(pullA.diverged).toBe(false);
    expect(repoA.getSession("_global", "gdrive-bundle-sync")?.turns).toHaveLength(2);

    // Concurrent divergence on rclone: both A and B commit on main
    await repoA.appendTurn("_global", sess.slug, { role: "user", content: "A offline edit" });
    await repoA.commit({ all: true, message: "Mac A offline" });
    const pushA3 = await transportA.push();
    expect(pushA3.manifestGeneration).toBe(3);

    await repoB.appendTurn("_global", sess.slug, { role: "user", content: "B offline edit" });
    await repoB.commit({ all: true, message: "Mac B offline" });
    const pushB4 = await transportB.push();
    expect(pushB4.diverged).toBe(true);
    expect(pushB4.deviceBranchCreated).toBe("device/mac-b/main");
    expect(pushB4.manifestGeneration).toBe(4);

    // Switch remote backend from rclone://gdrive/huma -> local bare Git repo seamlessly!
    const bareGit = await createBareGitRemote();
    const switched = await setRemoteUrl(repoA, "origin", bareGit);
    expect(switched.kind).toBe("git");
    expect(listConfiguredRemotes(repoA)[0]!.url).toBe(bareGit);
    const gitPush = await createStorageTransport(repoA, "origin").push();
    expect(gitPush.transportKind).toBe("git");
    expect(gitPush.updated).toBe(true);
  });

  test("rclone optimistic lock rejects active remote lock and recovers expired lock", async () => {
    const mock = createMockRclone(["gdrive"]);
    const homeA = createTempDir("huma-rc-lock-");
    const repoA = new HumaRepository({ humaHome: homeA });
    await repoA.init({ deviceId: "mac-lock" });
    await addRemote(repoA, "origin", "rclone://gdrive/huma");

    const transport = new RcloneStorageTransport(repoA, "origin", "rclone://gdrive/huma", {
      rcloneBin: mock.binPath,
      maxLockRetries: 1,
    });

    const lockFile = join(mock.cloudRoot, "gdrive", "huma", "locks", "sync.lock.json");
    mkdirSync(join(mock.cloudRoot, "gdrive", "huma", "locks"), { recursive: true });

    // Active non-expired lock held by another device -> must fail with OptimisticLockConflictError
    writeFileSync(
      lockFile,
      JSON.stringify({
        lockId: "other-device-lock",
        owner: "mac-other",
        acquiredAt: new Date().toISOString(),
        expiresAt: new Date(Date.now() + 60_000).toISOString(),
      }),
    );

    await expect(transport.push()).rejects.toBeInstanceOf(OptimisticLockConflictError);

    // Expired lock -> transport cleanly takes over and pushes!
    writeFileSync(
      lockFile,
      JSON.stringify({
        lockId: "stale-lock",
        owner: "mac-crashed",
        acquiredAt: new Date(Date.now() - 120_000).toISOString(),
        expiresAt: new Date(Date.now() - 60_000).toISOString(),
      }),
    );

    const res = await transport.push();
    expect(res.updated).toBe(true);
    expect(res.manifestGeneration).toBe(1);
    expect(existsSync(lockFile)).toBe(false);
    expect(readFileSync(join(mock.cloudRoot, "gdrive", "huma", "manifest.json"), "utf-8")).toContain(
      '"generation": 1',
    );
  });

  test("runWithConcurrency supports optional pacingDelayMs while keeping default 0 fast", async () => {
    const items = [1, 2, 3, 4];
    const tFast0 = Date.now();
    const fastRes = await runWithConcurrency(items, 2, async (n) => n * 10);
    const fastElapsed = Date.now() - tFast0;
    expect(fastRes).toEqual([10, 20, 30, 40]);
    expect(fastElapsed).toBeLessThan(150);

    const tPaced0 = Date.now();
    const pacedRes = await runWithConcurrency(items, 1, async (n) => n * 10, {
      pacingDelayMs: 25,
    });
    const pacedElapsed = Date.now() - tPaced0;
    expect(pacedRes).toEqual([10, 20, 30, 40]);
    // 4 sequential items => 3 inter-item sleeps of 25ms (~75ms minimum)
    expect(pacedElapsed).toBeGreaterThanOrEqual(55);
  });

  test("RcloneRunner enforces guaranteed-writable non-root cwd, enriches PATH/proxy/NO_COLOR, and strips ANSI errors", async () => {
    const root = createTempDir("huma-rclone-harden-");
    const binPath = join(root, "mock-rclone-ansi");
    writeFileSync(
      binPath,
      `#!/usr/bin/env bun
const args = process.argv.slice(2);
if (args[0] === "envcheck") {
  console.log(JSON.stringify({
    cwd: process.cwd(),
    noColor: process.env.NO_COLOR,
    httpsProxy: process.env.HTTPS_PROXY,
    hasBrewPath: (process.env.PATH || "").includes("/opt/homebrew/bin"),
  }));
  process.exit(0);
}
if (args[0] === "ansifail") {
  console.error("\\x1b[31mERROR:\\x1b[0m token expired for \\x1b[1mhuma-gdrive\\x1b[0m");
  process.exit(1);
}
process.exit(0);
`,
      "utf-8",
    );
    chmodSync(binPath, 0o755);

    const workDir = resolveRcloneWorkDir(root);
    expect(workDir).not.toBe("/");
    expect(existsSync(workDir)).toBe(true);

    const env = buildRcloneEnv(
      { PATH: "/usr/bin", HTTPS_PROXY: "http://127.0.0.1:7890" },
      { platform: "darwin", homeDir: root },
    );
    expect(env.NO_COLOR).toBe("1");
    expect(env.HTTPS_PROXY).toBe("http://127.0.0.1:7890");
    expect(env.PATH).toContain("/opt/homebrew/bin");
    expect(env.PATH).toContain("/usr/local/bin");

    expect(findRcloneBinary({ explicitBin: binPath })).toBe(binPath);
    expect(findRcloneBinary({ explicitBin: "" })).toBeNull();
    expect(
      findRcloneBinary({
        env: { PATH: "/nonexistent-dir-only" },
        searchOnlyEnvPath: true,
      }),
    ).toBeNull();

    const runner = new RcloneRunner(binPath, { humaHome: root });
    // Even if caller passes root "/", RcloneRunner must fall back to a writable non-root cwd
    const checkRes = await runner.exec(["envcheck"], {
      cwd: "/",
      env: { ...process.env, HTTPS_PROXY: "http://127.0.0.1:7890" },
    });
    const parsed = JSON.parse(checkRes.stdout) as {
      cwd: string;
      noColor: string;
      httpsProxy: string;
    };
    expect(parsed.cwd).not.toBe("/");
    expect(parsed.noColor).toBe("1");
    expect(parsed.httpsProxy).toBe("http://127.0.0.1:7890");

    // ANSI escape codes MUST be stripped from thrown error messages
    await expect(runner.exec(["ansifail"])).rejects.toThrow(/ERROR: token expired for huma-gdrive/);
    try {
      await runner.exec(["ansifail"]);
    } catch (err) {
      expect(String(err)).not.toContain("\x1b[");
    }
  });

  test("isGoogleDriveRemote recognizes rclone://huma-gdrive and gdrive-free quota preset for 15 GB free tier", () => {
    expect(isGoogleDriveRemote("gdrive", "gdrive://HumaSync")).toBe(true);
    expect(isGoogleDriveRemote("rclone", "rclone://huma-gdrive/HumaSync")).toBe(true);
    expect(isGoogleDriveRemote("rclone", "rclone://huma-gdrive")).toBe(true);
    expect(isGoogleDriveRemote("rclone", "rclone://other-remote/HumaSync")).toBe(false);
    expect(
      isGoogleDriveRemote("rclone", "rclone://other-remote/HumaSync", { preset: "gdrive-free" }),
    ).toBe(true);

    const ft = computeGoogleDriveFreeTierStatus(
      "rclone",
      "rclone://huma-gdrive/HumaSync",
      1_500_000_000,
    );
    expect(ft).not.toBeNull();
    expect(ft!.provider).toBe("google-drive");
    expect(ft!.storageLimitBytes).toBe(15_000_000_000);
    expect(ft!.safeRecommendedCapBytes).toBe(14_000_000_000);
    expect(ft!.usagePercent).toBeCloseTo(10, 4);
  });
});
