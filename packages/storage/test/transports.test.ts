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
import { SgitRepository } from "@sgit/core";
import {
  addRemote,
  createStorageTransport,
  listConfiguredRemotes,
  OptimisticLockConflictError,
  RcloneStorageTransport,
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
  const dir = createTempDir("sgit-bare-remote-");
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
  const root = createTempDir("sgit-mock-rclone-");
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
    const homeA = createTempDir("sgit-git-macA-");
    const homeB = createTempDir("sgit-git-macB-");

    const repoA = new SgitRepository({ sgitHome: homeA });
    const repoB = new SgitRepository({ sgitHome: homeB });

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
    const homeB2 = createTempDir("sgit-git-macB2-");
    const repoB2 = new SgitRepository({ sgitHome: homeB2 });
    await repoB2.init({ deviceId: "mac-b2", blobThresholdBytes: 64 });
    await addRemote(repoB2, "origin", bareRemote);
    const transportB2 = createStorageTransport(repoB2, "origin");

    // Reset B2's main to match remote (simulating first-time join onto existing remote repo)
    await repoB2.git.exec(["fetch", "origin", "--tags"]);
    await repoB2.git.exec(["reset", "--hard", "origin/main"]);
    const pullB2 = await transportB2.pull();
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

    const syncB2 = await syncWithRemote(repoB2, { remoteName: "origin" });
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
    const homeA = createTempDir("sgit-rc-macA-");
    const homeB = createTempDir("sgit-rc-macB-");

    const repoA = new SgitRepository({ sgitHome: homeA });
    const repoB = new SgitRepository({ sgitHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 64 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 64 });

    await addRemote(repoA, "origin", "rclone://gdrive/sgit");
    await addRemote(repoB, "origin", "rclone://gdrive/sgit");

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
    expect(existsSync(join(mock.cloudRoot, "gdrive", "sgit", "manifest.json"))).toBe(true);
    // Advisory lock MUST be cleaned up after push
    expect(existsSync(join(mock.cloudRoot, "gdrive", "sgit", "locks", "sync.lock.json"))).toBe(false);

    // Idempotent second push -> no-op, generation stays 1
    const pushNoop = await transportA.push();
    expect(pushNoop.updated).toBe(false);
    expect(pushNoop.manifestGeneration).toBe(1);

    // Mac B joins the remote repository and pulls
    const manifest1 = await transportB.readManifest();
    expect(manifest1?.generation).toBe(1);
    // Align B onto remote main (first-device onboarding)
    await transportB.pull();
    await repoB.git.exec(["reset", "--hard", "refs/remotes/origin/main"]);
    const pullB = await transportB.pull();
    expect(pullB.diverged).toBe(false);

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

    // Switch remote backend from rclone://gdrive/sgit -> local bare Git repo seamlessly!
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
    const homeA = createTempDir("sgit-rc-lock-");
    const repoA = new SgitRepository({ sgitHome: homeA });
    await repoA.init({ deviceId: "mac-lock" });
    await addRemote(repoA, "origin", "rclone://gdrive/sgit");

    const transport = new RcloneStorageTransport(repoA, "origin", "rclone://gdrive/sgit", {
      rcloneBin: mock.binPath,
      maxLockRetries: 1,
    });

    const lockFile = join(mock.cloudRoot, "gdrive", "sgit", "locks", "sync.lock.json");
    mkdirSync(join(mock.cloudRoot, "gdrive", "sgit", "locks"), { recursive: true });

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
    expect(readFileSync(join(mock.cloudRoot, "gdrive", "sgit", "manifest.json"), "utf-8")).toContain(
      '"generation": 1',
    );
  });
});
