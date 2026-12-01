import { afterEach, describe, expect, test } from "bun:test";
import { randomBytes } from "node:crypto";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { getBlobCacheAbsPath, HumaRepository, shortHash } from "@huma/core";
import {
  BundleManifestSchema,
  CiphertextIntegrityError,
  COMPRESSION_ALGO_GZIP,
  COMPRESSION_ALGO_NONE,
  COMPRESSION_MAGIC,
  decodeStorageObjectAsync,
  decodeStoragePayload,
  encodeStorageObjectAsync,
  encodeStoragePayload,
  hasCompressionMagic,
  hasEncryptionMagic,
  isLikelyIncompressible,
  MissingEncryptionKeyError,
  ObjectBundleTransport,
  type RemoteObjectStore,
  resolveSyncConcurrency,
  runWithConcurrency,
  WrongEncryptionKeyError,
} from "../src/index.ts";

const tempDirs: string[] = [];
const savedConcurrencyEnv = process.env.HUMA_SYNC_CONCURRENCY;

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  if (savedConcurrencyEnv === undefined) {
    delete process.env.HUMA_SYNC_CONCURRENCY;
  } else {
    process.env.HUMA_SYNC_CONCURRENCY = savedConcurrencyEnv;
  }
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

interface InstrumentedBucketOptions {
  transportKind?: RemoteObjectStore["transportKind"];
  writeDelayMs?: number;
  readDelayMs?: number;
  existsDelayMs?: number;
}

function createInstrumentedBucketStore(options?: InstrumentedBucketOptions) {
  const objects = new Map<string, { bytes: Uint8Array; etag: string }>();
  let etagSeq = 0;

  let existsCalls = 0;
  let blobExistsCalls = 0;
  let blobWriteCalls = 0;
  let blobReadCalls = 0;
  let bundleReadCalls = 0;

  let inFlightBlobWrites = 0;
  let maxInFlightBlobWrites = 0;
  let inFlightBlobReads = 0;
  let maxInFlightBlobReads = 0;
  let inFlightBundleReads = 0;
  let maxInFlightBundleReads = 0;

  const store: RemoteObjectStore = {
    transportKind: options?.transportKind ?? "cf-r2",
    supportsConditionalWrite: true,
    async verify() {
      return { ok: true, message: "Instrumented bucket ready." };
    },
    async read(key) {
      const clean = key.replace(/^\/+/, "");
      const isBlob = clean.startsWith("blobs/");
      const isBundle = clean.startsWith("bundles/");
      if (isBlob) {
        blobReadCalls += 1;
        inFlightBlobReads += 1;
        maxInFlightBlobReads = Math.max(maxInFlightBlobReads, inFlightBlobReads);
      }
      if (isBundle) {
        bundleReadCalls += 1;
        inFlightBundleReads += 1;
        maxInFlightBundleReads = Math.max(maxInFlightBundleReads, inFlightBundleReads);
      }
      try {
        if (options?.readDelayMs) {
          await Bun.sleep(options.readDelayMs);
        }
        const entry = objects.get(clean);
        if (!entry) return null;
        return { bytes: new Uint8Array(entry.bytes), etag: entry.etag };
      } finally {
        if (isBlob) inFlightBlobReads -= 1;
        if (isBundle) inFlightBundleReads -= 1;
      }
    },
    async write(key, bytes, writeOpts) {
      const clean = key.replace(/^\/+/, "");
      const isBlob = clean.startsWith("blobs/");
      if (isBlob) {
        blobWriteCalls += 1;
        inFlightBlobWrites += 1;
        maxInFlightBlobWrites = Math.max(maxInFlightBlobWrites, inFlightBlobWrites);
      }
      try {
        if (options?.writeDelayMs) {
          await Bun.sleep(options.writeDelayMs);
        }
        const existing = objects.get(clean);
        if (writeOpts?.ifNoneMatch === "*" && existing) {
          throw new Error("Object already exists");
        }
        if (writeOpts?.ifMatch && (!existing || existing.etag !== writeOpts.ifMatch)) {
          throw new Error("ETag mismatch");
        }
        etagSeq += 1;
        const etag = `"etag-${etagSeq}-${shortHash(bytes, 8)}"`;
        objects.set(clean, { bytes: new Uint8Array(bytes), etag });
        return { etag };
      } finally {
        if (isBlob) inFlightBlobWrites -= 1;
      }
    },
    async exists(key) {
      const clean = key.replace(/^\/+/, "");
      existsCalls += 1;
      if (clean.startsWith("blobs/")) {
        blobExistsCalls += 1;
      }
      if (options?.existsDelayMs) {
        await Bun.sleep(options.existsDelayMs);
      }
      return objects.has(clean);
    },
    async delete(key) {
      objects.delete(key.replace(/^\/+/, ""));
    },
  };

  return {
    store,
    objects,
    resetMetrics() {
      existsCalls = 0;
      blobExistsCalls = 0;
      blobWriteCalls = 0;
      blobReadCalls = 0;
      bundleReadCalls = 0;
      maxInFlightBlobWrites = 0;
      maxInFlightBlobReads = 0;
      maxInFlightBundleReads = 0;
    },
    metrics() {
      return {
        existsCalls,
        blobExistsCalls,
        blobWriteCalls,
        blobReadCalls,
        bundleReadCalls,
        maxInFlightBlobWrites,
        maxInFlightBlobReads,
        maxInFlightBundleReads,
      };
    },
  };
}

describe("Storage Sync Performance & Parallel Codec", () => {
  test("manifest.blobs index eliminates ALL redundant remote exists() calls on subsequent pushes across fresh transports", async () => {
    const bucket = createInstrumentedBucketStore();
    const homeA = createTempDir("huma-perf-index-a-");
    const repoA = new HumaRepository({ humaHome: homeA });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });

    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Manifest Blob Index Session",
      slug: "manifest-blob-index",
      sourceHarness: "antigravity",
    });

    const blobShas: string[] = [];
    for (let i = 0; i < 5; i += 1) {
      const payload = new TextEncoder().encode(`SESSION_BLOB_CONTENT_${i}_`.repeat(40));
      const art = await repoA.writeArtifact("_global", sess.slug, `blob-${i}.bin`, payload);
      expect(art.storedAsBlobPointer).toBe(true);
      blobShas.push(art.pointer!.sha256);
    }
    await repoA.commit({ all: true, message: "Initial commit with 5 blobs" });

    // 1st push uploads all 5 blobs and indexes them in manifest.json
    const transport1 = new ObjectBundleTransport(repoA, "origin", "cf-r2://perf-vault", bucket.store);
    const push1 = await transport1.push();
    expect(push1.updated).toBe(true);
    expect(push1.blobsUploaded).toBe(5);
    expect(push1.blobsSkippedExisting).toBe(0);
    expect(push1.rawBytesUploaded).toBeGreaterThan(0);
    expect(push1.wireBytesUploaded).toBeGreaterThan(0);
    expect(push1.wireBytesUploaded!).toBeLessThan(push1.rawBytesUploaded!);
    expect(typeof push1.durationMs).toBe("number");

    const manifestAfterPush1 = await transport1.readManifest();
    expect(manifestAfterPush1).not.toBeNull();
    for (const sha of blobShas) {
      expect(manifestAfterPush1!.blobs[sha]).toBeDefined();
      expect(manifestAfterPush1!.blobs[sha]!.sizeBytes).toBeGreaterThan(128);
      expect(Date.parse(manifestAfterPush1!.blobs[sha]!.uploadedAt)).not.toBeNaN();
    }

    // 2nd push on a BRAND-NEW transport instance (cold in-memory cache!) with a new text turn only
    await repoA.appendTurn("_global", sess.slug, {
      role: "user",
      content: "Follow-up turn with no new blobs",
    });
    await repoA.commit({ all: true, message: "Second commit with zero new blobs" });

    bucket.resetMetrics();
    const transport2 = new ObjectBundleTransport(repoA, "origin", "cf-r2://perf-vault", bucket.store);
    const push2 = await transport2.push();
    expect(push2.updated).toBe(true);
    expect(push2.blobsUploaded).toBe(0);
    expect(push2.blobsSkippedExisting).toBe(5);
    expect(push2.rawBytesUploaded).toBe(0);
    expect(push2.wireBytesUploaded).toBe(0);
    // CRITICAL ASSERTION: ZERO remote exists() calls for all 5 previously indexed blobs!
    expect(bucket.metrics().existsCalls).toBe(0);
    expect(bucket.metrics().blobExistsCalls).toBe(0);
    expect(bucket.metrics().blobWriteCalls).toBe(0);

    // 3rd push on another fresh transport instance with 1 brand-new blob -> ONLY 1 exists() call!
    const newArt = await repoA.writeArtifact(
      "_global",
      sess.slug,
      "blob-5.bin",
      new TextEncoder().encode("BRAND_NEW_BLOB_6_".repeat(40)),
    );
    expect(newArt.storedAsBlobPointer).toBe(true);
    await repoA.commit({ all: true, message: "Third commit with 1 new blob" });

    bucket.resetMetrics();
    const transport3 = new ObjectBundleTransport(repoA, "origin", "cf-r2://perf-vault", bucket.store);
    const push3 = await transport3.push();
    expect(push3.updated).toBe(true);
    expect(push3.blobsUploaded).toBe(1);
    expect(push3.blobsSkippedExisting).toBe(5);
    expect(bucket.metrics().existsCalls).toBe(1);
    expect(bucket.metrics().blobWriteCalls).toBe(1);

    const manifestAfterPush3 = await transport3.readManifest();
    expect(Object.keys(manifestAfterPush3!.blobs)).toHaveLength(6);
    expect(manifestAfterPush3!.blobs[newArt.pointer!.sha256]).toBeDefined();
  });

  test("uploads blobs, downloads blobs, and fetches missing bundles concurrently within bounded concurrency", async () => {
    const bucket = createInstrumentedBucketStore({
      writeDelayMs: 45,
      readDelayMs: 45,
    });
    const homeA = createTempDir("huma-perf-par-a-");
    const homeB = createTempDir("huma-perf-par-b-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });

    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Parallel Transfer Session",
      slug: "parallel-transfers",
      sourceHarness: "antigravity",
    });

    const expectedBlobs = new Map<string, Uint8Array>();
    for (let i = 0; i < 8; i += 1) {
      const data = new TextEncoder().encode(`PARALLEL_BLOB_${i}_PAYLOAD_`.repeat(60));
      expectedBlobs.set(`part-${i}.bin`, data);
      await repoA.writeArtifact("_global", sess.slug, `part-${i}.bin`, data);
    }
    await repoA.commit({ all: true, message: "Commit 1 with 8 blobs" });

    const transportA = new ObjectBundleTransport(repoA, "origin", "cf-r2://par-vault", bucket.store, {
      concurrency: 4,
    });
    const push1 = await transportA.push();
    expect(push1.blobsUploaded).toBe(8);
    expect(bucket.metrics().maxInFlightBlobWrites).toBeGreaterThan(1);
    expect(bucket.metrics().maxInFlightBlobWrites).toBeLessThanOrEqual(4);

    // Push 3 more incremental commits so manifest has 4 distinct bundles
    for (let c = 2; c <= 4; c += 1) {
      await repoA.appendTurn("_global", sess.slug, {
        role: "user",
        content: `Incremental commit turn #${c}`,
      });
      await repoA.commit({ all: true, message: `Commit ${c}` });
      await transportA.push();
    }

    // Fresh Device B pulls all 4 bundles AND all 8 blobs concurrently!
    bucket.resetMetrics();
    const transportB = new ObjectBundleTransport(repoB, "origin", "cf-r2://par-vault", bucket.store, {
      concurrency: 4,
    });
    const pullB = await transportB.pull();
    expect(pullB.updated).toBe(true);
    expect(pullB.blobsDownloaded).toBe(8);
    expect(bucket.metrics().bundleReadCalls).toBe(4);
    expect(bucket.metrics().maxInFlightBundleReads).toBeGreaterThan(1);
    expect(bucket.metrics().maxInFlightBundleReads).toBeLessThanOrEqual(4);
    expect(bucket.metrics().maxInFlightBlobReads).toBeGreaterThan(1);
    expect(bucket.metrics().maxInFlightBlobReads).toBeLessThanOrEqual(4);

    // Verify all turns and every blob reconstructed bit-for-bit
    expect(repoB.getSession("_global", sess.slug)?.turns).toHaveLength(3);
    for (const [name, expected] of expectedBlobs.entries()) {
      const actual = repoB.readArtifact("_global", sess.slug, name);
      expect(actual).not.toBeNull();
      expect(Buffer.compare(Buffer.from(actual!.content), Buffer.from(expected))).toBe(0);
    }
  });

  test("runWithConcurrency and resolveSyncConcurrency preserve ordering, respect limits, and honor HUMA_SYNC_CONCURRENCY", async () => {
    delete process.env.HUMA_SYNC_CONCURRENCY;
    expect(resolveSyncConcurrency()).toBe(6);
    process.env.HUMA_SYNC_CONCURRENCY = "10";
    expect(resolveSyncConcurrency()).toBe(10);
    expect(resolveSyncConcurrency(3)).toBe(3);

    expect(await runWithConcurrency([], 4, async (x) => x)).toEqual([]);

    let inFlight = 0;
    let maxInFlight = 0;
    const out = await runWithConcurrency([0, 1, 2, 3, 4, 5, 6, 7], 3, async (item) => {
      inFlight += 1;
      maxInFlight = Math.max(maxInFlight, inFlight);
      await Bun.sleep(20);
      inFlight -= 1;
      return item * 10;
    });
    expect(out).toEqual([0, 10, 20, 30, 40, 50, 60, 70]);
    expect(maxInFlight).toBeGreaterThan(1);
    expect(maxInFlight).toBeLessThanOrEqual(3);
  });

  test("detects incompressible magic formats and high-entropy random payloads, storing HUMACMP1 algo 0x00 with zero bloat", async () => {
    // Verify all magic-byte signatures
    const makeSample = (magic: number[], extraLen = 4096): Uint8Array => {
      const buf = new Uint8Array(magic.length + extraLen);
      buf.set(magic, 0);
      // Even with compressible trailing bytes, magic sniff short-circuits compression immediately!
      buf.fill(0x41, magic.length);
      return buf;
    };

    const samples: Array<[string, Uint8Array]> = [
      ["PNG", makeSample([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])],
      ["JPEG", makeSample([0xff, 0xd8, 0xff, 0xe0])],
      ["GIF", makeSample([0x47, 0x49, 0x46, 0x38, 0x39, 0x61])],
      [
        "WebP",
        makeSample([0x52, 0x49, 0x46, 0x46, 0x00, 0x10, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50]),
      ],
      ["ZIP", makeSample([0x50, 0x4b, 0x03, 0x04])],
      ["GZIP", makeSample([0x1f, 0x8b, 0x08, 0x00])],
      ["ZSTD", makeSample([0x28, 0xb5, 0x2f, 0xfd])],
      ["BZIP2", makeSample([0x42, 0x5a, 0x68, 0x39])],
      ["XZ", makeSample([0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00])],
      ["PDF", makeSample([0x25, 0x50, 0x44, 0x46, 0x2d, 0x31, 0x2e, 0x37])],
      ["MP4", makeSample([0x00, 0x00, 0x00, 0x20, 0x66, 0x74, 0x79, 0x70])],
    ];

    for (const [label, sample] of samples) {
      expect(isLikelyIncompressible(sample), `expected ${label} to be incompressible`).toBe(true);

      const syncFramed = encodeStoragePayload(sample);
      const asyncFramed = await encodeStorageObjectAsync(sample);

      for (const framed of [syncFramed, asyncFramed]) {
        expect(hasCompressionMagic(framed)).toBe(true);
        expect(new TextDecoder("ascii").decode(framed.subarray(0, 8))).toBe(COMPRESSION_MAGIC);
        expect(framed[8]).toBe(COMPRESSION_ALGO_NONE);
        // Zero gzip overhead: strictly 9-byte HUMACMP1 header + raw payload
        expect(framed.byteLength).toBe(sample.byteLength + 9);
      }

      // Cross-decode sync <-> async
      expect(Buffer.compare(Buffer.from(decodeStoragePayload(asyncFramed)), Buffer.from(sample))).toBe(0);
      expect(
        Buffer.compare(Buffer.from(await decodeStorageObjectAsync(syncFramed)), Buffer.from(sample)),
      ).toBe(0);
    }

    // Plain SQLite / JSON should NOT be flagged by magic sniff and SHOULD compress with gzip (0x01)
    const sqliteLike = new TextEncoder().encode(
      `SQLite format 3\0${JSON.stringify({ step: 1, content: "Repeated structured row data" })}\n`.repeat(
        1000,
      ),
    );
    expect(isLikelyIncompressible(sqliteLike)).toBe(false);
    const compressedAsync = await encodeStorageObjectAsync(sqliteLike);
    expect(hasCompressionMagic(compressedAsync)).toBe(true);
    expect(compressedAsync[8]).toBe(COMPRESSION_ALGO_GZIP);
    expect(compressedAsync.byteLength).toBeLessThan(sqliteLike.byteLength * 0.05);
    expect(
      Buffer.compare(Buffer.from(await decodeStorageObjectAsync(compressedAsync)), Buffer.from(sqliteLike)),
    ).toBe(0);

    // High-entropy random payload without known magic header -> ratio >= 0.96 -> falls back to raw 0x00!
    const randomPayload = new Uint8Array(randomBytes(32_768));
    // Ensure it doesn't accidentally collide with a 2-byte GZIP magic
    randomPayload[0] = 0x01;
    randomPayload[1] = 0x02;
    expect(isLikelyIncompressible(randomPayload)).toBe(false);

    const encodedRandomSync = encodeStoragePayload(randomPayload);
    const encodedRandomAsync = await encodeStorageObjectAsync(randomPayload);
    expect(encodedRandomSync[8]).toBe(COMPRESSION_ALGO_NONE);
    expect(encodedRandomAsync[8]).toBe(COMPRESSION_ALGO_NONE);
    expect(encodedRandomAsync.byteLength).toBe(randomPayload.byteLength + 9);
    expect(
      Buffer.compare(
        Buffer.from(await decodeStorageObjectAsync(encodedRandomAsync)),
        Buffer.from(randomPayload),
      ),
    ).toBe(0);
  });

  test("encodeStorageObjectAsync / decodeStorageObjectAsync support passphrase & raw keys, sync interop, and tamper detection", async () => {
    const plain = new TextEncoder().encode("Async encrypted session payload ".repeat(500));
    const passphrase = "async-vault-passphrase-2026";
    const rawKeyHex = randomBytes(32).toString("hex");

    const encPass = await encodeStorageObjectAsync(plain, { secret: passphrase });
    const encRaw = await encodeStorageObjectAsync(plain, { secret: rawKeyHex });
    expect(hasEncryptionMagic(encPass)).toBe(true);
    expect(hasEncryptionMagic(encRaw)).toBe(true);

    // Async round-trip & sync interop both ways
    expect(
      Buffer.compare(
        Buffer.from(await decodeStorageObjectAsync(encPass, { secret: passphrase })),
        Buffer.from(plain),
      ),
    ).toBe(0);
    expect(
      Buffer.compare(Buffer.from(decodeStoragePayload(encPass, { secret: passphrase })), Buffer.from(plain)),
    ).toBe(0);
    expect(
      Buffer.compare(
        Buffer.from(await decodeStorageObjectAsync(encRaw, { secret: rawKeyHex })),
        Buffer.from(plain),
      ),
    ).toBe(0);

    const syncEnc = encodeStoragePayload(plain, { secret: passphrase });
    expect(
      Buffer.compare(
        Buffer.from(await decodeStorageObjectAsync(syncEnc, { secret: passphrase })),
        Buffer.from(plain),
      ),
    ).toBe(0);

    // Missing key, wrong key, and tampered ciphertext / authTag / IV / truncated errors
    await expect(decodeStorageObjectAsync(encPass)).rejects.toBeInstanceOf(MissingEncryptionKeyError);
    await expect(
      decodeStorageObjectAsync(encPass, { secret: "wrong-passphrase" }),
    ).rejects.toBeInstanceOf(WrongEncryptionKeyError);

    const tamperedBody = new Uint8Array(encPass);
    tamperedBody[tamperedBody.length - 1]! ^= 0xff;
    await expect(
      decodeStorageObjectAsync(tamperedBody, { secret: passphrase }),
    ).rejects.toBeInstanceOf(CiphertextIntegrityError);

    const tamperedTag = new Uint8Array(encPass);
    tamperedTag[50]! ^= 0x40;
    await expect(
      decodeStorageObjectAsync(tamperedTag, { secret: passphrase }),
    ).rejects.toBeInstanceOf(CiphertextIntegrityError);

    const tamperedIv = new Uint8Array(encPass);
    tamperedIv[36]! ^= 0x10;
    await expect(
      decodeStorageObjectAsync(tamperedIv, { secret: passphrase }),
    ).rejects.toBeInstanceOf(CiphertextIntegrityError);

    await expect(
      decodeStorageObjectAsync(encPass.subarray(0, 24), { secret: passphrase }),
    ).rejects.toBeInstanceOf(CiphertextIntegrityError);

    // Legacy unframed raw bytes pass through untouched even when secret is configured
    const legacyRaw = new TextEncoder().encode("LEGACY_UNFRAMED_BLOB_BYTES");
    expect(
      Buffer.compare(
        Buffer.from(await decodeStorageObjectAsync(legacyRaw, { secret: passphrase })),
        Buffer.from(legacyRaw),
      ),
    ).toBe(0);
  });

  test("legacy manifest.json without blobs field parses cleanly and automatically backfills blobs index on next push", async () => {
    const bucket = createInstrumentedBucketStore();
    const homeA = createTempDir("huma-legacy-manifest-a-");
    const homeB = createTempDir("huma-legacy-manifest-b-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });

    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Legacy Manifest Compat",
      slug: "legacy-manifest-compat",
      sourceHarness: "antigravity",
    });
    const blobBytes = new TextEncoder().encode("LEGACY_BLOB_DATA_".repeat(40));
    const art = await repoA.writeArtifact("_global", sess.slug, "trace.pb", blobBytes);
    await repoA.commit({ all: true, message: "Legacy initial commit" });

    const transportA1 = new ObjectBundleTransport(repoA, "origin", "cf-r2://legacy-idx", bucket.store);
    await transportA1.push();

    // Strip `blobs` field from remote manifest.json to simulate a pre-v0.2.3 manifest!
    const rawManifestEntry = bucket.objects.get("manifest.json")!;
    const strippedObj = JSON.parse(new TextDecoder().decode(rawManifestEntry.bytes)) as Record<
      string,
      unknown
    >;
    delete strippedObj.blobs;
    const parsedLegacy = BundleManifestSchema.parse(strippedObj);
    expect(parsedLegacy.blobs).toEqual({});
    bucket.objects.set("manifest.json", {
      bytes: new TextEncoder().encode(`${JSON.stringify(strippedObj, null, 2)}\n`),
      etag: '"legacy-etag-1"',
    });

    // Fresh Device B pulls cleanly from the legacy manifest without `blobs`
    const transportB = new ObjectBundleTransport(repoB, "origin", "cf-r2://legacy-idx", bucket.store);
    const pullB = await transportB.pull();
    expect(pullB.updated).toBe(true);
    expect(pullB.blobsDownloaded).toBe(1);

    // Fresh transport on Device A pushes a new commit -> discovers pre-existing blob once and backfills manifest.blobs!
    await repoA.appendTurn("_global", sess.slug, { role: "user", content: "Post-upgrade turn" });
    await repoA.commit({ all: true, message: "Upgrade push" });

    bucket.resetMetrics();
    const transportA2 = new ObjectBundleTransport(repoA, "origin", "cf-r2://legacy-idx", bucket.store);
    const pushUpgrade = await transportA2.push();
    expect(pushUpgrade.blobsUploaded).toBe(0);
    expect(pushUpgrade.blobsSkippedExisting).toBe(1);
    expect(bucket.metrics().existsCalls).toBe(1);

    // Confirm manifest.blobs was backfilled
    const upgradedManifest = await transportA2.readManifest();
    expect(upgradedManifest?.blobs[art.pointer!.sha256]).toBeDefined();

    // Subsequent fresh push now takes ZERO exists() calls!
    await repoA.appendTurn("_global", sess.slug, { role: "assistant", content: "Fast zero-exists turn" });
    await repoA.commit({ all: true, message: "Post-backfill push" });

    bucket.resetMetrics();
    const transportA3 = new ObjectBundleTransport(repoA, "origin", "cf-r2://legacy-idx", bucket.store);
    const pushZero = await transportA3.push();
    expect(pushZero.blobsUploaded).toBe(0);
    expect(pushZero.blobsSkippedExisting).toBe(1);
    expect(bucket.metrics().existsCalls).toBe(0);
  });

  test("RC-6: deduplicates & incrementalizes diverged device/* pushes, downloads device/* blobs on pull, supports fetchBlobsForRef, and surfaces missing blobs", async () => {
    const bucket = createInstrumentedBucketStore();
    const homeA = createTempDir("huma-div-a-");
    const homeB = createTempDir("huma-div-b-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });

    const transportA = new ObjectBundleTransport(repoA, "origin", "cf-r2://div-bucket", bucket.store);
    const transportB = new ObjectBundleTransport(repoB, "origin", "cf-r2://div-bucket", bucket.store);

    // 1. Common ancestor pushed by Device A, adopted by Device B
    const baseSess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Shared Base",
      sourceHarness: "antigravity",
    });
    await repoA.appendTurn("_global", baseSess.slug, { role: "user", content: "base turn" });
    await repoA.commit({ all: true, message: "Base commit" });
    await transportA.push();
    await transportB.pull();

    // 2. Device A advances main, Device B diverges with a >128 B .db blob artifact
    await repoA.appendTurn("_global", baseSess.slug, { role: "assistant", content: "main advance A" });
    await repoA.commit({ all: true, message: "Main commit on A" });
    await transportA.push();

    const dbPayloadB1 = new Uint8Array(512);
    for (let i = 0; i < dbPayloadB1.length; i += 1) dbPayloadB1[i] = (i * 19 + 3) & 0xff;
    const sessB = await repoB.createSession({
      projectFingerprint: "_global",
      title: "Device B Native Session",
      sourceHarness: "antigravity",
      sourceConversationId: "conv-b-div-1",
    });
    const artB1 = await repoB.writeArtifact(
      "_global",
      sessB.slug,
      ".huma-native/antigravity/conversation.db",
      dbPayloadB1,
    );
    expect(artB1.storedAsBlobPointer).toBe(true);
    await repoB.commit({ all: true, message: "Diverged commit 1 on B" });

    // First diverged push creates device/mac-b/main and uploads 1 bundle + 1 blob
    const pushDiv1 = await transportB.push();
    expect(pushDiv1.diverged).toBe(true);
    expect(pushDiv1.deviceBranchCreated).toBe("device/mac-b/main");
    expect(pushDiv1.updated).toBe(true);
    expect(pushDiv1.blobsUploaded).toBe(1);
    const manifestAfterDiv1 = (await transportB.readManifest())!;
    const bundleCountAfterDiv1 = manifestAfterDiv1.bundles.length;
    const tipDiv1 = manifestAfterDiv1.refs["refs/heads/device/mac-b/main"]!.commitSha;

    // 3. Re-pushing unchanged diverged Device B MUST be a NO-OP (ZERO new bundles uploaded!)
    const pushDivNoop = await transportB.push();
    expect(pushDivNoop.diverged).toBe(true);
    expect(pushDivNoop.deviceBranchCreated).toBe("device/mac-b/main");
    expect(pushDivNoop.updated).toBe(false);
    expect(pushDivNoop.blobsUploaded).toBe(0);
    const manifestAfterNoop = (await transportB.readManifest())!;
    expect(manifestAfterNoop.bundles.length).toBe(bundleCountAfterDiv1);

    // 4. Adding a second commit on diverged Device B uploads an INCREMENTAL bundle from tipDiv1!
    await repoB.appendTurn("_global", sessB.slug, { role: "user", content: "follow-up on B" });
    await repoB.commit({ all: true, message: "Diverged commit 2 on B" });
    const pushDiv2 = await transportB.push();
    expect(pushDiv2.diverged).toBe(true);
    expect(pushDiv2.updated).toBe(true);
    const manifestAfterDiv2 = (await transportB.readManifest())!;
    expect(manifestAfterDiv2.bundles.length).toBe(bundleCountAfterDiv1 + 1);
    expect(manifestAfterDiv2.bundles[manifestAfterDiv2.bundles.length - 1]!.baseSha).toBe(tipDiv1);

    // 5. Device A pulls -> automatically downloads Device B's .db blob from origin/device/mac-b/main!
    const pullA = await transportA.pull();
    expect(pullA.blobsDownloaded).toBe(1);
    expect(pullA.missingRemoteBlobs).toBeUndefined();
    const cachedBlobA = getBlobCacheAbsPath(repoA.paths, artB1.pointer!.sha256);
    expect(existsSync(cachedBlobA)).toBe(true);
    const snapBOnA = await repoA.getSessionAtRef("origin/device/mac-b/main", "_global", sessB.slug);
    expect(snapBOnA?.artifacts[0]?.missingBlob).toBe(false);
    expect(snapBOnA?.artifacts[0]?.content).toEqual(dbPayloadB1);

    // 6. On-demand fetchBlobsForRef recovers a pruned local blob cleanly!
    rmSync(cachedBlobA, { force: true });
    expect(existsSync(cachedBlobA)).toBe(false);
    const fetched = await transportA.fetchBlobsForRef("origin/device/mac-b/main");
    expect(fetched.downloaded).toBe(1);
    expect(fetched.missingRemote).toEqual([]);
    expect(existsSync(cachedBlobA)).toBe(true);

    // 7. Missing remote blob is surfaced in pull().missingRemoteBlobs (never silently swallowed!)
    rmSync(cachedBlobA, { force: true });
    await bucket.store.delete(`blobs/sha256/${artB1.pointer!.sha256.slice(0, 2)}/${artB1.pointer!.sha256}`);
    const pullMissing = await transportA.pull();
    expect(pullMissing.missingRemoteBlobs).toEqual([artB1.pointer!.sha256]);
  });
});
