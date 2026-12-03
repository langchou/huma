import { afterEach, describe, expect, test } from "bun:test";
import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  CLOUDFLARE_R2_FREE_CLASS_A_OPS,
  CLOUDFLARE_R2_FREE_CLASS_B_OPS,
  CLOUDFLARE_R2_FREE_STORAGE_BYTES,
  CLOUDFLARE_R2_SAFE_CAP_BYTES,
  HumaRepository,
  RemoteConfigEntrySchema,
  RemoteQuotaPolicySchema,
  shortHash,
} from "@huma/core";
import {
  addRemote,
  BundleManifestSchema,
  createR2FreeQuotaPolicy,
  getRemoteQuota,
  ObjectBundleTransport,
  PreconditionFailedError,
  type RemoteObjectStore,
  resolveRemoteQuotaPolicy,
  rotateRemote,
  setRemoteQuota,
  StorageManager,
  StorageQuotaExceededError,
} from "../src/index.ts";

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

interface InMemoryBucketOptions {
  transportKind?: RemoteObjectStore["transportKind"];
  supportsConditionalWrite?: boolean;
  deleteHook?: (key: string) => Promise<"proceed" | "skip"> | "proceed" | "skip";
}

function createInMemoryBucket(options?: InMemoryBucketOptions) {
  const objects = new Map<string, { bytes: Uint8Array; etag: string }>();
  let etagSeq = 0;
  let readCalls = 0;
  let writeCalls = 0;
  let deleteCalls = 0;
  let existsCalls = 0;

  const store: RemoteObjectStore = {
    transportKind: options?.transportKind ?? "cf-r2",
    supportsConditionalWrite: options?.supportsConditionalWrite ?? true,
    async verify() {
      return { ok: true, message: "In-memory bucket ready." };
    },
    async read(key) {
      readCalls += 1;
      const clean = key.replace(/^\/+/, "");
      const entry = objects.get(clean);
      if (!entry) return null;
      return { bytes: new Uint8Array(entry.bytes), etag: entry.etag };
    },
    async write(key, bytes, writeOpts) {
      writeCalls += 1;
      const clean = key.replace(/^\/+/, "");
      const existing = objects.get(clean);
      if (writeOpts?.ifNoneMatch === "*" && existing) {
        throw new PreconditionFailedError(`Object "${clean}" already exists.`);
      }
      if (writeOpts?.ifMatch && (!existing || existing.etag !== writeOpts.ifMatch)) {
        throw new PreconditionFailedError(`ETag mismatch for "${clean}".`);
      }
      etagSeq += 1;
      const etag = `"etag-${etagSeq}-${shortHash(bytes, 8)}"`;
      objects.set(clean, { bytes: new Uint8Array(bytes), etag });
      return { etag };
    },
    async exists(key) {
      existsCalls += 1;
      return objects.has(key.replace(/^\/+/, ""));
    },
    async delete(key) {
      deleteCalls += 1;
      const clean = key.replace(/^\/+/, "");
      if (options?.deleteHook) {
        const verdict = await options.deleteHook(clean);
        if (verdict === "skip") {
          return;
        }
      }
      objects.delete(clean);
    },
  };

  return {
    store,
    objects,
    totalStoredBytes(): number {
      let sum = 0;
      for (const [key, entry] of objects.entries()) {
        if (key.startsWith("locks/")) continue;
        sum += entry.bytes.byteLength;
      }
      return sum;
    },
    snapshot(): Map<string, string> {
      const snap = new Map<string, string>();
      for (const [k, v] of objects.entries()) {
        snap.set(k, `${v.etag}:${v.bytes.byteLength}:${shortHash(v.bytes, 12)}`);
      }
      return snap;
    },
    resetCounts() {
      readCalls = 0;
      writeCalls = 0;
      deleteCalls = 0;
      existsCalls = 0;
    },
    counts() {
      return { readCalls, writeCalls, deleteCalls, existsCalls };
    },
  };
}

describe("Remote Storage Quota, Pre-Upload Enforcement & 3-Stage Rotation", () => {
  test("schema constants, backward compatibility, and R2 free-tier preset defaults", () => {
    expect(CLOUDFLARE_R2_FREE_STORAGE_BYTES).toBe(10_000_000_000);
    expect(CLOUDFLARE_R2_SAFE_CAP_BYTES).toBe(9_500_000_000);
    expect(CLOUDFLARE_R2_FREE_CLASS_A_OPS).toBe(1_000_000);
    expect(CLOUDFLARE_R2_FREE_CLASS_B_OPS).toBe(10_000_000);

    // Backward-compatible remote entry without `quota`
    const legacy = RemoteConfigEntrySchema.parse({
      url: "cf-r2://huma-storage",
      kind: "cf-r2",
      updatedAt: new Date().toISOString(),
    });
    expect(legacy.quota).toBeUndefined();

    // Nullable maxBytes & maxAgeDays (shared JSON contract with Rust/Desktop)
    const nullablePolicy = RemoteQuotaPolicySchema.parse({
      preset: "unlimited",
      maxBytes: null,
      rotate: { maxAgeDays: null },
    });
    expect(nullablePolicy.maxBytes).toBeNull();
    expect(nullablePolicy.rotate?.maxAgeDays).toBeNull();
    expect(resolveRemoteQuotaPolicy(nullablePolicy).maxBytes).toBeNull();

    // R2 free preset defaults
    const r2Preset = createR2FreeQuotaPolicy();
    expect(r2Preset.preset).toBe("r2-free");
    expect(r2Preset.maxBytes).toBe(9_500_000_000);
    expect(r2Preset.onExceed).toBe("rotate");
    expect(r2Preset.warnPercent).toBe(80);
    expect(r2Preset.rotate).toMatchObject({
      compactBundles: true,
      keepRecentBundles: 2,
      pruneOrphanBlobs: true,
      evictOldestBlobs: false,
      targetPercent: 80,
    });
  });

  test("1. accurate byte breakdown & Cloudflare R2 10 GB free-tier calculation (single Class B manifest read)", async () => {
    const bucket = createInMemoryBucket({ transportKind: "cf-r2" });
    const home = createTempDir("huma-quota-breakdown-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });

    const sess = await repo.createSession({
      projectFingerprint: "_global",
      title: "Quota Breakdown Session",
      slug: "quota-breakdown",
      sourceHarness: "antigravity",
    });

    // Commit 1: blob A (8 KB random incompressible)
    const blobABytes = new Uint8Array(randomBytes(8 * 1024));
    const artA = await repo.writeArtifact("_global", sess.slug, "old-trace.bin", blobABytes);
    expect(artA.storedAsBlobPointer).toBe(true);
    await repo.commit({ all: true, message: "Commit 1 with blob A" });

    const transport = new ObjectBundleTransport(repo, "origin", "cf-r2://quota-vault", bucket.store, {
      quotaPolicy: createR2FreeQuotaPolicy(),
    });
    const push1 = await transport.push();
    expect(push1.updated).toBe(true);
    expect(push1.quotaStatus).toBeDefined();
    expect(push1.quotaStatus!.freeTierBytes).toBe(10_000_000_000);
    expect(push1.quotaStatus!.maxBytes).toBe(9_500_000_000);

    // Commit 2: remove old-trace.bin pointer (orphan blob A!), add active blob B (6 KB random)
    rmSync(join(repo.paths.repoDir, artA.repoRelPath), { force: true });
    const blobBBytes = new Uint8Array(randomBytes(6 * 1024));
    const artB = await repo.writeArtifact("_global", sess.slug, "active-trace.bin", blobBBytes);
    expect(artB.storedAsBlobPointer).toBe(true);
    await repo.commit({ all: true, message: "Commit 2 replaces blob A with blob B" });
    await transport.push();

    // Commit 3: text turn only (creates 3rd bundle)
    await repo.appendTurn("_global", sess.slug, {
      role: "assistant",
      content: "Summary after switching artifacts",
    });
    await repo.commit({ all: true, message: "Commit 3 text turn" });
    await transport.push();

    bucket.resetCounts();
    const report = await transport.measureQuota(repo);

    // Must read ONLY manifest.json (1 Class B op!)
    expect(bucket.counts().readCalls).toBe(1);
    expect(bucket.counts().writeCalls).toBe(0);
    expect(bucket.counts().deleteCalls).toBe(0);

    expect(report.supported).toBe(true);
    expect(report.remoteName).toBe("origin");
    expect(report.remoteUrl).toBe("cf-r2://quota-vault");
    expect(report.kind).toBe("cf-r2");
    expect(Date.parse(report.measuredAt)).not.toBeNaN();

    // Exact byte totals match bucket storage!
    expect(report.totalUsedBytes).toBe(
      report.bundlesBytes + report.blobsBytes + report.manifestBytes,
    );
    expect(report.totalUsedBytes).toBe(bucket.totalStoredBytes());

    expect(report.bundleCount).toBe(3);
    expect(report.supersededBundleCount).toBe(2);
    expect(report.activeBundlesBytes + report.supersededBundlesBytes).toBe(report.bundlesBytes);
    expect(report.supersededBundlesBytes).toBeGreaterThan(0);

    expect(report.blobCount).toBe(2);
    expect(report.orphanBlobCount).toBe(1);
    expect(report.referencedBlobsBytes + report.orphanBlobsBytes).toBe(report.blobsBytes);
    expect(report.orphanBlobsBytes).toBeGreaterThanOrEqual(8 * 1024);
    expect(report.referencedBlobsBytes).toBeGreaterThanOrEqual(6 * 1024);
    expect(report.reclaimableBytes).toBe(report.supersededBundlesBytes + report.orphanBlobsBytes);
    expect(report.activeRefCount).toBe(1);
    expect(report.oldestBlobAt).not.toBeNull();
    expect(report.newestBundleAt).not.toBeNull();

    // Cloudflare R2 10 GB free-tier tracking
    expect(report.freeTier).not.toBeNull();
    expect(report.freeTier!.provider).toBe("cloudflare-r2");
    expect(report.freeTier!.storageLimitBytes).toBe(10_000_000_000);
    expect(report.freeTier!.safeRecommendedCapBytes).toBe(9_500_000_000);
    expect(report.freeTier!.classALimitMonthly).toBe(1_000_000);
    expect(report.freeTier!.classBLimitMonthly).toBe(10_000_000);
    expect(report.freeTier!.usagePercent).toBeCloseTo(
      (report.totalUsedBytes / 10_000_000_000) * 100,
      8,
    );
    expect(report.capUsagePercent).toBeCloseTo((report.totalUsedBytes / 9_500_000_000) * 100, 8);
    expect(report.overWarning).toBe(false);
    expect(report.overCap).toBe(false);

    // Non-R2 WebDAV remote has freeTier === null, while r2:// S3 remote has R2 freeTier
    const webdavTransport = new ObjectBundleTransport(
      repo,
      "dav",
      "webdavs://dav.example.com/huma",
      createInMemoryBucket({ transportKind: "webdav" }).store,
    );
    const davReport = await webdavTransport.measureQuota(repo);
    expect(davReport.supported).toBe(true);
    expect(davReport.freeTier).toBeNull();

    const s3R2Transport = new ObjectBundleTransport(
      repo,
      "r2s3",
      "r2://my-r2-bucket/huma",
      createInMemoryBucket({ transportKind: "s3" }).store,
    );
    const r2S3Report = await s3R2Transport.measureQuota(repo);
    expect(r2S3Report.freeTier?.provider).toBe("cloudflare-r2");

    // Plain Git remote returns clean { supported: false } via StorageManager without crashing
    const bareGitDir = createTempDir("huma-plain-git-remote-");
    await addRemote(repo, "git-backup", bareGitDir);
    const mgr = new StorageManager(repo);
    const gitQuota = await mgr.getRemoteQuota("git-backup");
    expect(gitQuota.supported).toBe(false);
    expect(gitQuota.kind).toBe("git");
    expect(gitQuota.reason).toBeTruthy();

    const gitRotate = await mgr.rotateRemote("git-backup", { dryRun: true });
    expect(gitRotate.supported).toBe(false);
    expect(gitRotate.reason).toBeTruthy();
  });

  test('2. onExceed: "block" rejects over-cap push BEFORE writing any blob or bundle, while "warn" attaches warning and proceeds', async () => {
    const bucket = createInMemoryBucket({ transportKind: "cf-r2" });
    const home = createTempDir("huma-quota-block-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });

    const sess = await repo.createSession({
      projectFingerprint: "_global",
      title: "Block Policy Session",
      slug: "block-policy",
      sourceHarness: "codex",
    });

    await repo.writeArtifact("_global", sess.slug, "seed.bin", new Uint8Array(randomBytes(4 * 1024)));
    await repo.commit({ all: true, message: "Initial push" });

    const seedTransport = new ObjectBundleTransport(repo, "origin", "cf-r2://cap-vault", bucket.store);
    await seedTransport.push();

    const baselineQuota = await seedTransport.measureQuota(repo);
    const capBytes = baselineQuota.totalUsedBytes + 2 * 1024; // Room for 2 KB, NOT 12 KB!

    // Add a 12 KB incompressible blob that will exceed capBytes
    await repo.writeArtifact("_global", sess.slug, "too-big.bin", new Uint8Array(randomBytes(12 * 1024)));
    await repo.commit({ all: true, message: "Add 12 KB blob exceeding cap" });

    const snapBefore = bucket.snapshot();
    bucket.resetCounts();

    const blockTransport = new ObjectBundleTransport(repo, "origin", "cf-r2://cap-vault", bucket.store, {
      quotaPolicy: {
        preset: "custom",
        maxBytes: capBytes,
        warnPercent: 80,
        onExceed: "block",
      },
    });

    let caughtError: unknown;
    try {
      await blockTransport.push();
    } catch (err) {
      caughtError = err;
    }

    expect(caughtError).toBeInstanceOf(StorageQuotaExceededError);
    const qErr = caughtError as StorageQuotaExceededError;
    expect(qErr.remoteName).toBe("origin");
    expect(qErr.usedBytes).toBe(baselineQuota.totalUsedBytes);
    expect(qErr.maxBytes).toBe(capBytes);
    expect(qErr.projectedBytes).toBeGreaterThan(capBytes);
    expect(qErr.reclaimableBytes).toBe(0);
    expect(qErr.hint.length).toBeGreaterThan(0);

    // CRITICAL: ZERO writes and ZERO deletes before throwing!
    expect(bucket.counts().writeCalls).toBe(0);
    expect(bucket.counts().deleteCalls).toBe(0);
    expect(bucket.snapshot()).toEqual(snapBefore);

    // With onExceed: "warn", the exact same push proceeds and attaches quotaWarning + quotaStatus
    const warnTransport = new ObjectBundleTransport(repo, "origin", "cf-r2://cap-vault", bucket.store, {
      quotaPolicy: {
        preset: "custom",
        maxBytes: capBytes,
        warnPercent: 80,
        onExceed: "warn",
      },
    });
    const warnPush = await warnTransport.push();
    expect(warnPush.updated).toBe(true);
    expect(warnPush.blobsUploaded).toBe(1);
    expect(warnPush.quotaWarning).toBeTruthy();
    expect(warnPush.quotaStatus?.overCap).toBe(true);
    expect(warnPush.quotaStatus?.overWarning).toBe(true);
  });

  test('3. onExceed: "rotate" auto-compacts superseded bundles & prunes orphan blobs, push succeeds within maxBytes, and fresh Device B pulls every active session', async () => {
    const bucket = createInMemoryBucket({ transportKind: "cf-r2" });
    const homeA = createTempDir("huma-auto-rot-a-");
    const homeB = createTempDir("huma-auto-rot-b-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });

    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Auto Rotate Session",
      slug: "auto-rotate-session",
      sourceHarness: "claude-code",
    });

    // Commit 1: large 24 KB blob that will later become an orphan
    const orphanArt = await repoA.writeArtifact(
      "_global",
      sess.slug,
      "ephemeral.bin",
      new Uint8Array(randomBytes(24 * 1024)),
    );
    await repoA.appendTurn("_global", sess.slug, { role: "user", content: "Turn 1" });
    await repoA.commit({ all: true, message: "Commit 1 with 24 KB blob" });

    const initTransport = new ObjectBundleTransport(repoA, "origin", "cf-r2://rot-vault", bucket.store);
    await initTransport.push();

    // Commit 2: remove ephemeral.bin (orphans 24 KB blob on remote), add active 6 KB blob
    rmSync(join(repoA.paths.repoDir, orphanArt.repoRelPath), { force: true });
    const activePayload1 = new Uint8Array(randomBytes(6 * 1024));
    await repoA.writeArtifact("_global", sess.slug, "keep-1.bin", activePayload1);
    await repoA.appendTurn("_global", sess.slug, { role: "assistant", content: "Turn 2" });
    await repoA.commit({ all: true, message: "Commit 2 swap to keep-1.bin" });
    await initTransport.push();

    // Commit 3 & 4: additional turns + checkpoint so multiple superseded bundles accumulate
    await repoA.appendTurn("_global", sess.slug, { role: "user", content: "Turn 3" });
    await repoA.checkpoint({ name: "milestone-1", message: "Checkpoint 1" });
    await initTransport.push();

    await repoA.appendTurn("_global", sess.slug, { role: "assistant", content: "Turn 4" });
    await repoA.commit({ all: true, message: "Commit 4" });
    await initTransport.push();

    const preQuota = await initTransport.measureQuota(repoA);
    expect(preQuota.orphanBlobCount).toBe(1);
    expect(preQuota.supersededBundleCount).toBeGreaterThanOrEqual(2);
    expect(preQuota.reclaimableBytes).toBeGreaterThan(24 * 1024);

    // Commit 5: add a new 10 KB active blob
    const activePayload2 = new Uint8Array(randomBytes(10 * 1024));
    await repoA.writeArtifact("_global", sess.slug, "keep-2.bin", activePayload2);
    await repoA.appendTurn("_global", sess.slug, { role: "user", content: "Turn 5 final" });
    await repoA.commit({ all: true, message: "Commit 5 add keep-2.bin" });

    // Set cap strictly LESS than preQuota + 10 KB (so push MUST trigger auto-rotate!),
    // but comfortably above (preQuota - orphanBlob + 10 KB) so push succeeds after rotation!
    const maxBytes = preQuota.totalUsedBytes + 4 * 1024;

    const autoRotTransport = new ObjectBundleTransport(repoA, "origin", "cf-r2://rot-vault", bucket.store, {
      quotaPolicy: {
        preset: "custom",
        maxBytes,
        warnPercent: 80,
        onExceed: "rotate",
        rotate: {
          compactBundles: true,
          keepRecentBundles: 2,
          pruneOrphanBlobs: true,
          evictOldestBlobs: false,
          targetPercent: 80,
        },
      },
    });

    const pushRes = await autoRotTransport.push();
    expect(pushRes.updated).toBe(true);
    expect(pushRes.rotation).toBeDefined();
    expect(pushRes.rotation!.freedBytes).toBeGreaterThan(24 * 1024);
    expect(pushRes.rotation!.bundlesRemoved).toBeGreaterThanOrEqual(3);
    expect(pushRes.rotation!.orphanBlobsRemoved).toBe(1);
    expect(pushRes.rotation!.evictedBlobsRemoved).toBe(0);
    expect(pushRes.rotation!.compactedBundleKey).toBeTruthy();
    expect(pushRes.quotaStatus!.usedBytes).toBeLessThanOrEqual(maxBytes);

    // Orphan blob must be physically deleted from remote bucket
    const orphanKey = `blobs/sha256/${orphanArt.pointer!.sha256.slice(0, 2)}/${orphanArt.pointer!.sha256}`;
    expect(bucket.objects.has(orphanKey)).toBe(false);

    // Fresh Device B pulls from the rotated bucket and restores EVERY active session, turn, checkpoint & blob!
    const transportB = new ObjectBundleTransport(repoB, "origin", "cf-r2://rot-vault", bucket.store);
    const pullB = await transportB.pull();
    expect(pullB.updated).toBe(true);
    expect(pullB.missingRemoteBlobs).toBeUndefined();

    const restoredSession = repoB.getSession("_global", sess.slug);
    expect(restoredSession).not.toBeNull();
    expect(restoredSession!.turns.map((t) => t.content)).toEqual([
      "Turn 1",
      "Turn 2",
      "Turn 3",
      "Turn 4",
      "Turn 5 final",
    ]);

    const restored1 = repoB.readArtifact("_global", sess.slug, "keep-1.bin");
    const restored2 = repoB.readArtifact("_global", sess.slug, "keep-2.bin");
    expect(restored1).not.toBeNull();
    expect(restored2).not.toBeNull();
    expect(Buffer.compare(Buffer.from(restored1!.content), Buffer.from(activePayload1))).toBe(0);
    expect(Buffer.compare(Buffer.from(restored2!.content), Buffer.from(activePayload2))).toBe(0);

    const tagsB = await repoB.git.listTags("checkpoint/*");
    expect(tagsB.some((t) => t.name === "checkpoint/milestone-1")).toBe(true);

    // Verify if cap is STILL exceeded even after auto-rotate (evictOldestBlobs: false), push throws cleanly BEFORE uploading!
    const postQuota = await autoRotTransport.measureQuota(repoA);
    await repoA.writeArtifact(
      "_global",
      sess.slug,
      "way-too-huge.bin",
      new Uint8Array(randomBytes(20 * 1024)),
    );
    await repoA.commit({ all: true, message: "Commit 6 impossible cap" });

    const impossibleCap = postQuota.totalUsedBytes + 2 * 1024;
    const tightTransport = new ObjectBundleTransport(repoA, "origin", "cf-r2://rot-vault", bucket.store, {
      quotaPolicy: {
        preset: "custom",
        maxBytes: impossibleCap,
        onExceed: "rotate",
        rotate: {
          compactBundles: true,
          pruneOrphanBlobs: true,
          evictOldestBlobs: false,
          targetPercent: 80,
        },
      },
    });
    await expect(tightTransport.push()).rejects.toThrow(StorageQuotaExceededError);
    // Remote usage never exceeded impossibleCap
    const afterFailedQuota = await tightTransport.measureQuota(repoA);
    expect(afterFailedQuota.totalUsedBytes).toBeLessThanOrEqual(impossibleCap);
  });

  test("4. unfetched remote ref safety: rotation NEVER deletes blobs or bundle chains belonging to another device's unpulled branch", async () => {
    const bucket = createInMemoryBucket({ transportKind: "cf-r2" });
    const homeA = createTempDir("huma-unfetched-a-");
    const homeB = createTempDir("huma-unfetched-b-");
    const homeC = createTempDir("huma-unfetched-c-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    const repoC = new HumaRepository({ humaHome: homeC });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });
    await repoC.init({ deviceId: "mac-c", blobThresholdBytes: 128 });

    const sessA = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Shared Base Session",
      slug: "shared-base",
      sourceHarness: "antigravity",
    });
    const baseArt = await repoA.writeArtifact(
      "_global",
      sessA.slug,
      "base.bin",
      new Uint8Array(randomBytes(4 * 1024)),
    );
    await repoA.commit({ all: true, message: "Base commit" });

    const transportA = new ObjectBundleTransport(repoA, "origin", "cf-r2://team-vault", bucket.store);
    const transportB = new ObjectBundleTransport(repoB, "origin", "cf-r2://team-vault", bucket.store);
    const transportC = new ObjectBundleTransport(repoC, "origin", "cf-r2://team-vault", bucket.store);

    // Device A pushes Commit 1; Device B pulls Commit 1
    await transportA.push();
    await transportB.pull();

    // Device A advances main twice (without Device B knowing yet)
    await repoA.appendTurn("_global", sessA.slug, { role: "user", content: "Device A work 1" });
    await repoA.commit({ all: true, message: "Device A commit 2" });
    await transportA.push();
    await repoA.appendTurn("_global", sessA.slug, { role: "user", content: "Device A work 2" });
    await repoA.commit({ all: true, message: "Device A commit 3" });
    await transportA.push();

    // Device B diverges and pushes its own unpulled branch `refs/heads/device/mac-b/main` with a 10 KB blob!
    const deviceBPayload = new Uint8Array(randomBytes(10 * 1024));
    const devBArt = await repoB.writeArtifact("_global", sessA.slug, "device-b-only.bin", deviceBPayload);
    await repoB.appendTurn("_global", sessA.slug, { role: "user", content: "Device B diverged work" });
    await repoB.commit({ all: true, message: "Device B diverged commit" });
    const pushB = await transportB.push();
    expect(pushB.diverged).toBe(true);
    expect(pushB.deviceBranchCreated).toBe("device/mac-b/main");

    // Device A has NOT pulled `device/mac-b/main`!
    const quotaOnA = await transportA.measureQuota(repoA);
    expect(quotaOnA.unfetchedRefs).toContain("refs/heads/device/mac-b/main");
    // Conservative safety: orphanBlobCount MUST be 0 when any remote ref is unfetched!
    expect(quotaOnA.orphanBlobCount).toBe(0);

    // Device A runs rotation -> MUST skip unfetched ref and NEVER delete Device B's blob OR bundle chain!
    const rotateRes = await transportA.rotateStorage({
      dryRun: false,
      compactBundles: true,
      pruneOrphanBlobs: true,
      evictOldestBlobs: false,
    });
    expect(rotateRes.skippedUnfetchedRefs).toContain("refs/heads/device/mac-b/main");
    expect(rotateRes.orphanBlobsRemoved).toBe(0);

    // Verify Device B's blob and base blob are STILL present in the bucket!
    const devBBlobKey = `blobs/sha256/${devBArt.pointer!.sha256.slice(0, 2)}/${devBArt.pointer!.sha256}`;
    const baseBlobKey = `blobs/sha256/${baseArt.pointer!.sha256.slice(0, 2)}/${baseArt.pointer!.sha256}`;
    expect(bucket.objects.has(devBBlobKey)).toBe(true);
    expect(bucket.objects.has(baseBlobKey)).toBe(true);

    // Verify Device B's bundle chain is still intact: a fresh Device C can pull BOTH main AND device/mac-b/main!
    const pullC = await transportC.pull();
    expect(pullC.updated).toBe(true);
    expect(pullC.missingRemoteBlobs).toBeUndefined();
    const restoredDevBArt = repoC.readArtifact("_global", sessA.slug, "device-b-only.bin");
    expect(restoredDevBArt).not.toBeNull();
    expect(Buffer.compare(Buffer.from(restoredDevBArt!.content), Buffer.from(deviceBPayload))).toBe(0);
  });

  test("5. opt-in evictOldestBlobs: true FIFO eviction brings usage down to targetPercent while preserving Git refs and all text turns", async () => {
    const bucket = createInMemoryBucket({ transportKind: "cf-r2" });
    const homeA = createTempDir("huma-fifo-a-");
    const homeB = createTempDir("huma-fifo-b-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });

    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "FIFO Eviction Session",
      slug: "fifo-eviction",
      sourceHarness: "gemini-cli",
    });

    const oldArt = await repoA.writeArtifact(
      "_global",
      sess.slug,
      "1-oldest.bin",
      new Uint8Array(randomBytes(10 * 1024)),
    );
    await repoA.appendTurn("_global", sess.slug, { role: "user", content: "Important text turn 1" });
    await repoA.commit({ all: true, message: "Add oldest blob" });

    const midArt = await repoA.writeArtifact(
      "_global",
      sess.slug,
      "2-middle.bin",
      new Uint8Array(randomBytes(10 * 1024)),
    );
    await repoA.appendTurn("_global", sess.slug, { role: "assistant", content: "Important text turn 2" });
    await repoA.commit({ all: true, message: "Add middle blob" });

    const newestPayload = new Uint8Array(randomBytes(10 * 1024));
    const newArt = await repoA.writeArtifact("_global", sess.slug, "3-newest.bin", newestPayload);
    await repoA.appendTurn("_global", sess.slug, { role: "user", content: "Important text turn 3" });
    await repoA.commit({ all: true, message: "Add newest blob" });

    const transportA = new ObjectBundleTransport(repoA, "origin", "cf-r2://fifo-vault", bucket.store);
    await transportA.push();

    // Assign deterministic staggered timestamps in remote manifest.json
    const manifestObj = (await transportA.readManifest())!;
    manifestObj.blobs[oldArt.pointer!.sha256]!.uploadedAt = "2026-01-01T00:00:00.000Z";
    manifestObj.blobs[midArt.pointer!.sha256]!.uploadedAt = "2026-06-01T00:00:00.000Z";
    manifestObj.blobs[newArt.pointer!.sha256]!.uploadedAt = "2026-11-01T00:00:00.000Z";
    await bucket.store.write(
      "manifest.json",
      new TextEncoder().encode(`${JSON.stringify(manifestObj, null, 2)}\n`),
      { contentType: "application/json" },
    );

    const beforeQuota = await transportA.measureQuota(repoA);
    const maxBytes = beforeQuota.totalUsedBytes; // currently 100% of cap
    const targetPercent = 55; // target ~55% -> must evict oldest + middle, keep newest!
    const targetBytes = Math.floor((maxBytes * targetPercent) / 100);

    const rotateRes = await transportA.rotateStorage({
      dryRun: false,
      compactBundles: true,
      pruneOrphanBlobs: true,
      evictOldestBlobs: true,
      maxBytes,
      targetPercent,
    });

    expect(rotateRes.evictedBlobsRemoved).toBe(2);
    expect(rotateRes.evictedBlobsFreedBytes).toBeGreaterThanOrEqual(20 * 1024);
    expect(rotateRes.afterBytes).toBeLessThanOrEqual(targetBytes);

    // Oldest & middle blobs evicted, newest blob preserved!
    const manifestAfter = (await transportA.readManifest())!;
    expect(manifestAfter.blobs[oldArt.pointer!.sha256]).toBeUndefined();
    expect(manifestAfter.blobs[midArt.pointer!.sha256]).toBeUndefined();
    expect(manifestAfter.blobs[newArt.pointer!.sha256]).toBeDefined();

    // Fresh Device B pulls -> Git refs & ALL text turns preserved intact, newest blob downloads!
    const transportB = new ObjectBundleTransport(repoB, "origin", "cf-r2://fifo-vault", bucket.store);
    const pullB = await transportB.pull();
    expect(pullB.updated).toBe(true);
    expect(pullB.blobsDownloaded).toBe(1);
    expect(pullB.missingRemoteBlobs).toContain(oldArt.pointer!.sha256);
    expect(pullB.missingRemoteBlobs).toContain(midArt.pointer!.sha256);

    const restoredSession = repoB.getSession("_global", sess.slug);
    expect(restoredSession!.turns.map((t) => t.content)).toEqual([
      "Important text turn 1",
      "Important text turn 2",
      "Important text turn 3",
    ]);
    const restoredNewest = repoB.readArtifact("_global", sess.slug, "3-newest.bin");
    expect(restoredNewest).not.toBeNull();
    expect(Buffer.compare(Buffer.from(restoredNewest!.content), Buffer.from(newestPayload))).toBe(0);
  });

  test("6. dryRun: true reports exact reclaimable bytes without mutating remote objects or manifest", async () => {
    const bucket = createInMemoryBucket({ transportKind: "cf-r2" });
    const home = createTempDir("huma-dryrun-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });

    const sess = await repo.createSession({
      projectFingerprint: "_global",
      title: "Dry Run Session",
      slug: "dry-run-session",
      sourceHarness: "antigravity",
    });

    const art1 = await repo.writeArtifact(
      "_global",
      sess.slug,
      "temp.bin",
      new Uint8Array(randomBytes(14 * 1024)),
    );
    await repo.commit({ all: true, message: "Commit 1" });
    const transport = new ObjectBundleTransport(repo, "origin", "cf-r2://dryrun-vault", bucket.store);
    await transport.push();

    rmSync(join(repo.paths.repoDir, art1.repoRelPath), { force: true });
    await repo.writeArtifact("_global", sess.slug, "stay.bin", new Uint8Array(randomBytes(4 * 1024)));
    await repo.commit({ all: true, message: "Commit 2" });
    await transport.push();

    await repo.appendTurn("_global", sess.slug, { role: "user", content: "Commit 3 turn" });
    await repo.commit({ all: true, message: "Commit 3" });
    await transport.push();

    const snapBefore = bucket.snapshot();
    const manifestBefore = (await transport.readManifest())!;
    bucket.resetCounts();

    const dryResult = await transport.rotateStorage({ dryRun: true });
    expect(dryResult.dryRun).toBe(true);
    expect(dryResult.freedBytes).toBeGreaterThan(14 * 1024);
    expect(dryResult.bundlesRemoved).toBe(3);
    expect(dryResult.orphanBlobsRemoved).toBe(1);
    expect(dryResult.orphanBlobsFreedBytes).toBeGreaterThanOrEqual(14 * 1024);
    expect(dryResult.quotaAfter.supersededBundleCount).toBe(0);
    expect(dryResult.quotaAfter.orphanBlobCount).toBe(0);

    // Zero remote mutations during dry-run!
    expect(bucket.counts().writeCalls).toBe(0);
    expect(bucket.counts().deleteCalls).toBe(0);
    expect(bucket.snapshot()).toEqual(snapBefore);
    expect((await transport.readManifest())!.generation).toBe(manifestBefore.generation);

    // Now execute real rotation and confirm counts/bytes match dry-run!
    const realResult = await transport.rotateStorage({ dryRun: false });
    expect(realResult.dryRun).toBe(false);
    expect(realResult.bundlesRemoved).toBe(dryResult.bundlesRemoved);
    expect(realResult.orphanBlobsRemoved).toBe(dryResult.orphanBlobsRemoved);
    expect(realResult.orphanBlobsFreedBytes).toBe(dryResult.orphanBlobsFreedBytes);
    expect(realResult.beforeBytes).toBe(dryResult.beforeBytes);
    expect(Math.abs(realResult.afterBytes - dryResult.afterBytes)).toBeLessThan(64);
    expect(Math.abs(realResult.freedBytes - dryResult.freedBytes)).toBeLessThan(64);
    expect((await transport.readManifest())!.generation).toBe(manifestBefore.generation + 1);
  });

  test("delete failure retains manifest entry (no silent orphans) while 404 is treated as deleted", async () => {
    let failingSha = "";
    let alreadyMissingSha = "";

    const bucket = createInMemoryBucket({
      transportKind: "cf-r2",
      deleteHook(key) {
        if (failingSha && key.endsWith(failingSha)) {
          throw new Error("HTTP 500 transient storage error");
        }
        if (alreadyMissingSha && key.endsWith(alreadyMissingSha)) {
          throw new Error("HTTP 404 NoSuchKey");
        }
        return "proceed";
      },
    });

    const home = createTempDir("huma-del-resilience-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });

    const sess = await repo.createSession({
      projectFingerprint: "_global",
      title: "Delete Resilience Session",
      slug: "del-resilience",
      sourceHarness: "antigravity",
    });

    const artFail = await repo.writeArtifact(
      "_global",
      sess.slug,
      "fail.bin",
      new Uint8Array(randomBytes(4 * 1024)),
    );
    const art404 = await repo.writeArtifact(
      "_global",
      sess.slug,
      "gone.bin",
      new Uint8Array(randomBytes(4 * 1024)),
    );
    failingSha = artFail.pointer!.sha256;
    alreadyMissingSha = art404.pointer!.sha256;

    await repo.commit({ all: true, message: "Add two blobs" });
    const transport = new ObjectBundleTransport(repo, "origin", "cf-r2://resilience-vault", bucket.store);
    await transport.push();

    // Remove both artifacts so both become orphans
    rmSync(join(repo.paths.repoDir, artFail.repoRelPath), { force: true });
    rmSync(join(repo.paths.repoDir, art404.repoRelPath), { force: true });
    await repo.commit({ all: true, message: "Orphan both blobs" });
    await transport.push();

    const rot = await transport.rotateStorage({ dryRun: false, compactBundles: false });
    // 404 blob counted as removed; 500-error blob retained in manifest!
    expect(rot.orphanBlobsRemoved).toBe(1);
    const afterManifest = BundleManifestSchema.parse(await transport.readManifest());
    expect(afterManifest.blobs[alreadyMissingSha]).toBeUndefined();
    expect(afterManifest.blobs[failingSha]).toBeDefined();
  });

  test("setRemoteQuota persists per-remote policy in config.json and integrates with StorageManager", async () => {
    const home = createTempDir("huma-quota-config-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a" });
    await addRemote(repo, "origin", "cf-r2://my-sessions");

    const r2Set = setRemoteQuota(repo, "origin", { preset: "r2-free" });
    expect(r2Set.policy.preset).toBe("r2-free");
    expect(r2Set.policy.maxBytes).toBe(9_500_000_000);
    expect(r2Set.resolvedPolicy.onExceed).toBe("rotate");
    expect(r2Set.resolvedPolicy.rotate.evictOldestBlobs).toBe(false);

    // Partial update preserves existing cap while flipping evictOldestBlobs & warnPercent
    const patched = setRemoteQuota(repo, "origin", {
      warnPercent: 70,
      rotate: { evictOldestBlobs: true, targetPercent: 75 },
    });
    expect(patched.resolvedPolicy.maxBytes).toBe(9_500_000_000);
    expect(patched.resolvedPolicy.warnPercent).toBe(70);
    expect(patched.resolvedPolicy.rotate.evictOldestBlobs).toBe(true);
    expect(patched.resolvedPolicy.rotate.targetPercent).toBe(75);

    // Switch to unlimited clears maxBytes
    const unlimited = setRemoteQuota(repo, "origin", { preset: "unlimited" });
    expect(unlimited.resolvedPolicy.preset).toBe("unlimited");
    expect(unlimited.resolvedPolicy.maxBytes).toBeNull();
    expect(repo.loadConfig().remotes.origin?.quota?.preset).toBe("unlimited");

    // Plain git remote via top-level helper functions
    const gitDir = createTempDir("huma-git-helper-");
    await addRemote(repo, "git-local", gitDir);
    const gitQ = await getRemoteQuota(repo, "git-local");
    expect(gitQ.supported).toBe(false);
    const gitR = await rotateRemote(repo, "git-local", { dryRun: true });
    expect(gitR.supported).toBe(false);
  });
});
