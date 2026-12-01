import { afterEach, describe, expect, test } from "bun:test";
import { randomBytes } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HumaRepository, shortHash } from "@huma/core";
import {
  addRemote,
  BundleManifestSchema,
  CfR2StorageTransport,
  CiphertextIntegrityError,
  COMPRESSION_MAGIC,
  computeKeyVerifier,
  createManifestKeyHint,
  createStorageTransport,
  decodeStoragePayload,
  deleteRemoteEncryptionPassphrase,
  deriveEncryptionKey,
  ENCRYPTION_KDF_RAW_KEY,
  ENCRYPTION_KDF_SCRYPT,
  ENCRYPTION_MAGIC,
  encodeStoragePayload,
  getRemoteEncryptionPassphrase,
  hasCompressionMagic,
  hasEncryptionMagic,
  inspectStoragePayload,
  MissingEncryptionKeyError,
  ObjectBundleTransport,
  type RemoteObjectStore,
  resolveRemoteEncryptionSecret,
  setRemoteEncryptionPassphrase,
  syncWithRemote,
  verifyManifestKeyHint,
  WrongEncryptionKeyError,
} from "../src/index.ts";

const tempDirs: string[] = [];
const activeServers: Array<{ stop: (closeActive?: boolean) => void }> = [];
const savedEnv = {
  HUMA_PASSPHRASE: process.env.HUMA_PASSPHRASE,
  HUMA_ENCRYPTION_KEY: process.env.HUMA_ENCRYPTION_KEY,
};

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function restoreEncryptionEnv(): void {
  if (savedEnv.HUMA_PASSPHRASE === undefined) {
    delete process.env.HUMA_PASSPHRASE;
  } else {
    process.env.HUMA_PASSPHRASE = savedEnv.HUMA_PASSPHRASE;
  }
  if (savedEnv.HUMA_ENCRYPTION_KEY === undefined) {
    delete process.env.HUMA_ENCRYPTION_KEY;
  } else {
    process.env.HUMA_ENCRYPTION_KEY = savedEnv.HUMA_ENCRYPTION_KEY;
  }
}

/**
 * Hermetic in-memory `RemoteObjectStore` simulating an R2 / S3 bucket so tests can directly
 * inspect and mutate stored object bytes (`manifest.json`, `bundles/*.bundle`, `blobs/sha256/*`).
 */
function createInMemoryBucketStore(transportKind: RemoteObjectStore["transportKind"] = "cf-r2") {
  const objects = new Map<string, { bytes: Uint8Array; etag: string }>();
  let etagSeq = 0;

  const store: RemoteObjectStore = {
    transportKind,
    supportsConditionalWrite: true,
    async verify() {
      return { ok: true, message: "Mock bucket ready." };
    },
    async read(key) {
      const clean = key.replace(/^\/+/, "");
      const entry = objects.get(clean);
      if (!entry) return null;
      return { bytes: new Uint8Array(entry.bytes), etag: entry.etag };
    },
    async write(key, bytes, options) {
      const clean = key.replace(/^\/+/, "");
      const existing = objects.get(clean);
      if (options?.ifNoneMatch === "*" && existing) {
        throw new Error("Object already exists");
      }
      if (options?.ifMatch && (!existing || existing.etag !== options.ifMatch)) {
        throw new Error("ETag mismatch");
      }
      etagSeq += 1;
      const etag = `"etag-${etagSeq}-${shortHash(bytes, 8)}"`;
      objects.set(clean, { bytes: new Uint8Array(bytes), etag });
      return { etag };
    },
    async exists(key) {
      return objects.has(key.replace(/^\/+/, ""));
    },
    async delete(key) {
      objects.delete(key.replace(/^\/+/, ""));
    },
  };

  return { store, objects };
}

/**
 * Hermetic executable mock `wrangler` CLI script backed by a local directory so
 * `CfR2StorageTransport` (`cf-r2://<bucket>/<prefix>`) runs full subprocess execution end-to-end.
 */
function createMockWrangler(buckets: string[] = ["huma-vault"]): {
  binPath: string;
  r2Root: string;
} {
  const root = createTempDir("huma-mock-wrangler-");
  const r2Root = join(root, "r2");
  for (const b of buckets) {
    mkdirSync(join(r2Root, b), { recursive: true });
  }
  const binPath = join(root, "mock-wrangler");

  const script = `#!/usr/bin/env bun
import { copyFileSync, existsSync, mkdirSync, readdirSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";

const R2_ROOT = ${JSON.stringify(r2Root)};
const args = process.argv.slice(2);

if (args[0] === "whoami") {
  console.log("Logged in as test@huma.dev");
  process.exit(0);
}

if (args[0] === "r2" && args[1] === "bucket" && args[2] === "list") {
  for (const name of readdirSync(R2_ROOT)) {
    console.log("name: " + name);
  }
  process.exit(0);
}

if (args[0] === "r2" && args[1] === "object") {
  const action = args[2];
  const spec = args[3] ?? "";
  const slashIdx = spec.indexOf("/");
  if (slashIdx <= 0) {
    console.error("Invalid object spec: " + spec);
    process.exit(1);
  }
  const bucket = spec.slice(0, slashIdx);
  const key = spec.slice(slashIdx + 1);
  const target = join(R2_ROOT, bucket, key);

  const fileIdx = args.indexOf("--file");
  const fileArg = fileIdx !== -1 ? args[fileIdx + 1] : undefined;

  if (action === "get") {
    if (!existsSync(target)) {
      console.error("The specified key does not exist (NoSuchKey 404).");
      process.exit(1);
    }
    if (!fileArg) process.exit(1);
    mkdirSync(dirname(fileArg), { recursive: true });
    copyFileSync(target, fileArg);
    process.exit(0);
  }

  if (action === "put") {
    if (!fileArg || !existsSync(fileArg)) process.exit(1);
    mkdirSync(dirname(target), { recursive: true });
    copyFileSync(fileArg, target);
    process.exit(0);
  }

  if (action === "delete") {
    if (existsSync(target)) rmSync(target, { force: true });
    process.exit(0);
  }
}

console.error("Unsupported mock wrangler invocation: " + args.join(" "));
process.exit(1);
`;

  writeFileSync(binPath, script, "utf-8");
  chmodSync(binPath, 0o755);
  return { binPath, r2Root };
}

function collectFilesRecursively(dir: string): string[] {
  if (!existsSync(dir)) return [];
  const results: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...collectFilesRecursively(full));
    } else {
      results.push(full);
    }
  }
  return results;
}

function startMockWebdavServer() {
  const dirs = new Set<string>(["/", "/dav"]);
  const files = new Map<string, { bytes: Uint8Array; etag: string }>();
  let etagCounter = 0;

  const parentDir = (p: string) => {
    const idx = p.lastIndexOf("/");
    return idx <= 0 ? "/" : p.slice(0, idx);
  };

  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    async fetch(req) {
      const url = new URL(req.url);
      const path = decodeURIComponent(url.pathname).replace(/\/+$/, "") || "/";
      const method = req.method.toUpperCase();

      if (method === "PROPFIND") {
        return dirs.has(path) || files.has(path)
          ? new Response("<multistatus/>", { status: 207 })
          : new Response("Not Found", { status: 404 });
      }
      if (method === "MKCOL") {
        if (dirs.has(path)) return new Response("Exists", { status: 405 });
        if (!dirs.has(parentDir(path))) return new Response("Missing parent", { status: 409 });
        dirs.add(path);
        return new Response(null, { status: 201 });
      }
      if (method === "GET") {
        const entry = files.get(path);
        if (!entry) return new Response("Not Found", { status: 404 });
        return new Response(entry.bytes, { status: 200, headers: { ETag: entry.etag } });
      }
      if (method === "HEAD") {
        const entry = files.get(path);
        if (!entry) return new Response(null, { status: 404 });
        return new Response(null, { status: 200, headers: { ETag: entry.etag } });
      }
      if (method === "PUT") {
        if (!dirs.has(parentDir(path))) return new Response("No parent", { status: 409 });
        const existing = files.get(path);
        const ifNoneMatch = req.headers.get("if-none-match");
        const ifMatch = req.headers.get("if-match");
        if (ifNoneMatch === "*" && existing) return new Response("Exists", { status: 412 });
        if (ifMatch && (!existing || existing.etag !== ifMatch)) {
          return new Response("Conflict", { status: 412 });
        }
        const bytes = new Uint8Array(await req.arrayBuffer());
        etagCounter += 1;
        const etag = `"v${etagCounter}"`;
        files.set(path, { bytes, etag });
        return new Response(null, { status: existing ? 204 : 201, headers: { ETag: etag } });
      }
      if (method === "DELETE") {
        files.delete(path);
        return new Response(null, { status: 204 });
      }
      return new Response("Unsupported", { status: 405 });
    },
  });

  activeServers.push(server);
  return { port: server.port, files };
}

afterEach(() => {
  restoreEncryptionEnv();
  while (activeServers.length > 0) {
    activeServers.pop()!.stop(true);
  }
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("Crypto & Compression Storage Codec", () => {
  test("automatic HUMACMP1 lossless compression achieves >90% savings on >1 MiB payloads and preserves legacy raw bytes", () => {
    delete process.env.HUMA_PASSPHRASE;
    delete process.env.HUMA_ENCRYPTION_KEY;

    // 1.3 MiB repetitive protobuf/JSON session trace log
    const line = JSON.stringify({
      role: "assistant",
      model: "claude-opus-4-6",
      thinking: "Analyzing repository tree and verifying bundle transport invariants...",
      content: "Completed step verification across 42 workspace files.",
    });
    const largePlain = new TextEncoder().encode(`${line}\n`.repeat(6_000));
    expect(largePlain.byteLength).toBeGreaterThan(1_048_576);

    const compressed = encodeStoragePayload(largePlain);
    expect(hasCompressionMagic(compressed)).toBe(true);
    expect(hasEncryptionMagic(compressed)).toBe(false);
    expect(new TextDecoder("ascii").decode(compressed.subarray(0, 8))).toBe(COMPRESSION_MAGIC);
    expect(compressed[8]).toBe(0x01); // gzip algo byte
    expect(compressed.byteLength).toBeLessThan(largePlain.byteLength * 0.05);

    const roundTrip = decodeStoragePayload(compressed);
    expect(Buffer.compare(Buffer.from(roundTrip), Buffer.from(largePlain))).toBe(0);

    // Edge cases: empty payload & literal magic-prefixed user payload (must unwrap strictly once!)
    const emptyEncoded = encodeStoragePayload(new Uint8Array(0));
    expect(decodeStoragePayload(emptyEncoded).byteLength).toBe(0);

    const literalMagicInput = new TextEncoder().encode("HUMACMP1\x01not-actually-gzipped-data");
    const framedMagicInput = encodeStoragePayload(literalMagicInput);
    expect(
      Buffer.compare(Buffer.from(decodeStoragePayload(framedMagicInput)), Buffer.from(literalMagicInput)),
    ).toBe(0);

    // Legacy raw-bytes backward compatibility (unframed Git bundle & raw binary blob)
    const legacyGitBundle = new TextEncoder().encode("# v2 git bundle\n1111111111111111111111111111111111111111 refs/heads/main\n\nPACK...");
    expect(inspectStoragePayload(legacyGitBundle).format).toBe("raw");
    expect(
      Buffer.compare(Buffer.from(decodeStoragePayload(legacyGitBundle)), Buffer.from(legacyGitBundle)),
    ).toBe(0);
    // Even when a decryption secret IS configured on the client, unframed legacy objects decode transparently!
    expect(
      Buffer.compare(
        Buffer.from(decodeStoragePayload(legacyGitBundle, { secret: "some-passphrase" })),
        Buffer.from(legacyGitBundle),
      ),
    ).toBe(0);
  });

  test("HUMAENC1 AES-256-GCM enforces unique random salt/IV, supports scrypt passphrases & 32B hex/base64 keys, and verifies key hints", () => {
    const plain = new TextEncoder().encode("Confidential session transcript payload ".repeat(200));
    const passphrase = "correct-horse-battery-staple-huma";

    const enc1 = encodeStoragePayload(plain, { secret: passphrase });
    const enc2 = encodeStoragePayload(plain, { secret: passphrase });

    expect(hasEncryptionMagic(enc1)).toBe(true);
    expect(new TextDecoder("ascii").decode(enc1.subarray(0, 8))).toBe(ENCRYPTION_MAGIC);
    expect(enc1[8]).toBe(0x01); // version 1
    expect(enc1[9]).toBe(ENCRYPTION_KDF_SCRYPT);

    // Salt [10..26) and IV [34..46) and ciphertexts MUST be distinct across encryptions
    expect(Buffer.compare(Buffer.from(enc1.subarray(10, 26)), Buffer.from(enc2.subarray(10, 26)))).not.toBe(0);
    expect(Buffer.compare(Buffer.from(enc1.subarray(34, 46)), Buffer.from(enc2.subarray(34, 46)))).not.toBe(0);
    expect(Buffer.compare(Buffer.from(enc1.subarray(62)), Buffer.from(enc2.subarray(62)))).not.toBe(0);

    // Ciphertext wraps compressed payload and hides plaintext completely
    expect(enc1.byteLength).toBeLessThan(plain.byteLength * 0.25);
    expect(new TextDecoder("utf-8", { fatal: false }).decode(enc1)).not.toContain("Confidential session");

    expect(Buffer.compare(Buffer.from(decodeStoragePayload(enc1, { secret: passphrase })), Buffer.from(plain))).toBe(0);
    expect(Buffer.compare(Buffer.from(decodeStoragePayload(enc2, { secret: passphrase })), Buffer.from(plain))).toBe(0);

    // Raw 32-byte key support: 64-char hex, 44-char base64, and Uint8Array(32) interop!
    const rawKeyBytes = randomBytes(32);
    const hexKey = rawKeyBytes.toString("hex");
    const b64Key = rawKeyBytes.toString("base64");

    const encWithHex = encodeStoragePayload(plain, { secret: hexKey });
    expect(encWithHex[9]).toBe(ENCRYPTION_KDF_RAW_KEY);

    // Decrypting with base64 representation or raw Uint8Array of the exact same 32-byte key succeeds!
    expect(
      Buffer.compare(Buffer.from(decodeStoragePayload(encWithHex, { secret: b64Key })), Buffer.from(plain)),
    ).toBe(0);
    expect(
      Buffer.compare(Buffer.from(decodeStoragePayload(encWithHex, { secret: rawKeyBytes })), Buffer.from(plain)),
    ).toBe(0);

    // Manifest keyHint & HMAC verifier checks
    const salt = randomBytes(16);
    const { key } = deriveEncryptionKey(passphrase, salt);
    const fp = computeKeyVerifier(key);
    expect(fp).toMatch(/^[0-9a-f]{32}$/);
    expect(fp).not.toContain(passphrase);

    const hint = createManifestKeyHint(passphrase);
    expect(verifyManifestKeyHint(passphrase, hint)).toBe(true);
    expect(verifyManifestKeyHint("wrong-passphrase", hint)).toBe(false);
    expect(verifyManifestKeyHint(hexKey, hint)).toBe(false);
  });

  test("rejects missing passphrase, wrong passphrase, and tampered ciphertext / IV / authTag / AAD with distinct errors", () => {
    const plain = new TextEncoder().encode("Top secret architecture discussion");
    const secret = "my-strong-vault-passphrase";
    const encrypted = encodeStoragePayload(plain, { secret });

    // 1. Missing passphrase -> MissingEncryptionKeyError with actionable flag/env instructions
    expect(() => decodeStoragePayload(encrypted)).toThrow(MissingEncryptionKeyError);
    expect(() => decodeStoragePayload(encrypted, { secret: "   " })).toThrow(MissingEncryptionKeyError);
    try {
      decodeStoragePayload(encrypted);
    } catch (err) {
      expect((err as Error).message).toMatch(/--passphrase|HUMA_PASSPHRASE/);
    }

    // 2. Wrong passphrase or wrong key kind -> WrongEncryptionKeyError
    expect(() => decodeStoragePayload(encrypted, { secret: "wrong-vault-passphrase" })).toThrow(
      WrongEncryptionKeyError,
    );
    expect(() => decodeStoragePayload(encrypted, { secret: randomBytes(32).toString("hex") })).toThrow(
      WrongEncryptionKeyError,
    );

    // 3. Ciphertext body bit-flip -> CiphertextIntegrityError (AES-256-GCM tag failure)
    const tamperedBody = new Uint8Array(encrypted);
    tamperedBody[tamperedBody.length - 1]! ^= 0x01;
    expect(() => decodeStoragePayload(tamperedBody, { secret })).toThrow(CiphertextIntegrityError);

    // 4. GCM 16-byte authTag bit-flip [46..62) -> CiphertextIntegrityError
    const tamperedTag = new Uint8Array(encrypted);
    tamperedTag[50]! ^= 0x80;
    expect(() => decodeStoragePayload(tamperedTag, { secret })).toThrow(CiphertextIntegrityError);

    // 5. 12-byte IV bit-flip [34..46) -> CiphertextIntegrityError
    const tamperedIv = new Uint8Array(encrypted);
    tamperedIv[36]! ^= 0x04;
    expect(() => decodeStoragePayload(tamperedIv, { secret })).toThrow(CiphertextIntegrityError);

    // 6. Truncated HUMAENC1 frame -> CiphertextIntegrityError
    expect(() => decodeStoragePayload(encrypted.subarray(0, 30), { secret })).toThrow(
      CiphertextIntegrityError,
    );
  });

  test("full 2-device encrypted push -> pull over cf-r2:// (bundles + >1 MiB blobs), wrong/missing passphrase guard, and tampering detection", async () => {
    delete process.env.HUMA_PASSPHRASE;
    delete process.env.HUMA_ENCRYPTION_KEY;

    const mockWrangler = createMockWrangler(["huma-vault"]);
    const cfR2Opts = { wranglerCommand: [mockWrangler.binPath] };
    const passphrase = "vault-passphrase-alpha-9921";

    const homeA = createTempDir("huma-enc-macA-");
    const homeB = createTempDir("huma-enc-macB-");
    const homeC = createTempDir("huma-enc-macC-");

    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    const repoC = new HumaRepository({ humaHome: homeC });

    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 1024 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 1024 });
    await repoC.init({ deviceId: "mac-c", blobThresholdBytes: 1024 });

    // Configure cf-r2:// remote on Device A with stored encryption passphrase in 0600 credentials.json
    const addedA = await addRemote(repoA, "origin", "cf-r2://huma-vault/team-sync", {
      passphrase,
    });
    expect(addedA.kind).toBe("cf-r2");
    expect(addedA.hasStoredCredentials).toBe(true);
    expect(addedA.hasEncryptionPassphrase).toBe(true);
    expect(getRemoteEncryptionPassphrase(repoA, "origin")).toBe(passphrase);
    expect(statSync(repoA.paths.credentialsPath).mode & 0o777).toBe(0o600);
    expect(readFileSync(repoA.paths.configPath, "utf-8")).not.toContain(passphrase);

    const transportA = createStorageTransport(repoA, "origin", undefined, cfR2Opts) as CfR2StorageTransport;
    expect((await transportA.verify()).ok).toBe(true);

    // Device A writes confidential session turns + a >1.2 MiB .pb trace blob
    const secretTurnMarker = "ULTRA_SECRET_PROMPT_MARKER_77123";
    const secretBlobMarker = "SENSITIVE_PROTOBUF_BLOB_TRACE_88441";

    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Encrypted R2 Architecture Review",
      slug: "encrypted-r2-review",
      sourceHarness: "claude-code",
    });
    await repoA.appendTurn("_global", sess.slug, {
      role: "user",
      content: `Reviewing zero-knowledge key hierarchy: ${secretTurnMarker}`,
    });

    // Build >1.2 MiB (1,280,000+ bytes) artifact so it is stored as a content-addressed blob
    const largePbPayload = new TextEncoder().encode(
      `${secretBlobMarker}:frame_data_block_0123456789abcdef\n`.repeat(20_000),
    );
    expect(largePbPayload.byteLength).toBeGreaterThan(1_200_000);

    const artRes = await repoA.writeArtifact("_global", sess.slug, "session-trace.pb", largePbPayload, {
      mimeType: "application/x-protobuf",
    });
    expect(artRes.storedAsBlobPointer).toBe(true);

    await repoA.commit({ all: true, message: "Encrypted commit from Mac A" });
    await repoA.checkpoint({ name: "enc-v1", message: "Encrypted checkpoint v1" });

    const pushA = await transportA.push();
    expect(pushA.updated).toBe(true);
    expect(pushA.encrypted).toBe(true);
    expect(pushA.blobsUploaded).toBe(1);
    expect(pushA.manifestGeneration).toBe(1);

    // Inspect raw stored objects inside mock R2 bucket
    const bucketPrefixDir = join(mockWrangler.r2Root, "huma-vault", "team-sync");
    const manifestRaw = readFileSync(join(bucketPrefixDir, "manifest.json"), "utf-8");
    const manifest = BundleManifestSchema.parse(JSON.parse(manifestRaw));
    expect(manifest.encrypted).toBe(true);
    expect(manifest.keyHint).toBeTruthy();
    expect(verifyManifestKeyHint(passphrase, manifest.keyHint!)).toBe(true);
    expect(manifestRaw).not.toContain(passphrase);
    expect(manifestRaw).not.toContain(secretTurnMarker);

    const bundleFiles = collectFilesRecursively(join(bucketPrefixDir, "bundles"));
    const blobFiles = collectFilesRecursively(join(bucketPrefixDir, "blobs"));
    expect(bundleFiles).toHaveLength(1);
    expect(blobFiles).toHaveLength(1);

    const rawBundleBytes = new Uint8Array(readFileSync(bundleFiles[0]!));
    const rawBlobBytes = new Uint8Array(readFileSync(blobFiles[0]!));

    // Both bundle and >1 MiB blob MUST start with HUMAENC1, be compressed, and leak zero plaintext!
    expect(hasEncryptionMagic(rawBundleBytes)).toBe(true);
    expect(hasEncryptionMagic(rawBlobBytes)).toBe(true);
    expect(rawBlobBytes.byteLength).toBeLessThan(largePbPayload.byteLength * 0.05);

    const rawBundleText = new TextDecoder("utf-8", { fatal: false }).decode(rawBundleBytes);
    const rawBlobText = new TextDecoder("utf-8", { fatal: false }).decode(rawBlobBytes);
    expect(rawBundleText).not.toContain(secretTurnMarker);
    expect(rawBundleText).not.toContain("git bundle");
    expect(rawBlobText).not.toContain(secretBlobMarker);

    // Device B mounts cf-r2:// WITHOUT passphrase -> pull AND push must both fail clearly!
    await addRemote(repoB, "origin", "cf-r2://huma-vault/team-sync");
    const transportB = createStorageTransport(repoB, "origin", undefined, cfR2Opts);

    await expect(transportB.pull()).rejects.toBeInstanceOf(MissingEncryptionKeyError);

    // Verify Device B cannot accidentally push unencrypted bundles or blobs into the encrypted remote!
    const localSessB = await repoB.createSession({
      projectFingerprint: "_global",
      title: "Unencrypted local draft",
      slug: "unencrypted-draft",
      sourceHarness: "codex",
    });
    await repoB.writeArtifact(
      "_global",
      localSessB.slug,
      "draft.bin",
      new TextEncoder().encode("UNENCRYPTED_LEAK_CHECK_".repeat(200)),
    );
    await repoB.commit({ all: true, message: "Local draft on B" });
    await expect(transportB.push()).rejects.toBeInstanceOf(MissingEncryptionKeyError);
    // Still only 1 bundle & 1 blob in remote bucket (zero unencrypted leak!)
    expect(collectFilesRecursively(join(bucketPrefixDir, "bundles"))).toHaveLength(1);
    expect(collectFilesRecursively(join(bucketPrefixDir, "blobs"))).toHaveLength(1);

    // Wrong passphrase on Device B -> clear WrongEncryptionKeyError
    await expect(transportB.pull({ passphrase: "wrong-passphrase-123" })).rejects.toBeInstanceOf(
      WrongEncryptionKeyError,
    );
    await expect(transportB.push({ passphrase: "wrong-passphrase-123" })).rejects.toBeInstanceOf(
      WrongEncryptionKeyError,
    );

    // Now configure the right passphrase on fresh Device C via setRemoteEncryptionPassphrase -> full pull & push!
    await addRemote(repoC, "origin", "cf-r2://huma-vault/team-sync");
    setRemoteEncryptionPassphrase(repoC, "origin", passphrase);
    const transportC = createStorageTransport(repoC, "origin", undefined, cfR2Opts);

    const pullC = await transportC.pull();
    expect(pullC.updated).toBe(true);
    expect(pullC.encrypted).toBe(true);
    expect(pullC.blobsDownloaded).toBe(1);

    const sessOnC = repoC.getSession("_global", "encrypted-r2-review");
    expect(sessOnC?.turns).toHaveLength(1);
    expect(sessOnC?.turns[0]?.content).toContain(secretTurnMarker);

    const blobOnC = repoC.readArtifact("_global", "encrypted-r2-review", "session-trace.pb");
    expect(blobOnC?.isBlobPointer).toBe(true);
    expect(blobOnC?.content.byteLength).toBe(largePbPayload.byteLength);
    expect(Buffer.compare(Buffer.from(blobOnC!.content), Buffer.from(largePbPayload))).toBe(0);

    // Device C appends turn 2 and pushes encrypted incremental bundle -> Device A pulls & fast-forwards!
    await repoC.appendTurn("_global", "encrypted-r2-review", {
      role: "assistant",
      content: "Encrypted reply from Device C",
    });
    await repoC.commit({ all: true, message: "Device C encrypted turn 2" });
    const pushC = await transportC.push();
    expect(pushC.updated).toBe(true);
    expect(pushC.encrypted).toBe(true);
    expect(pushC.manifestGeneration).toBe(2);

    const pullA = await transportA.pull();
    expect(pullA.updated).toBe(true);
    expect(repoA.getSession("_global", "encrypted-r2-review")?.turns).toHaveLength(2);

    // Delete passphrase helper cleanup check
    expect(deleteRemoteEncryptionPassphrase(repoC, "origin")).toBe(true);
    expect(getRemoteEncryptionPassphrase(repoC, "origin")).toBeNull();

    // Tamper with the stored encrypted blob in R2 bucket -> fresh Device D with RIGHT passphrase must reject!
    const corruptedBlob = new Uint8Array(readFileSync(blobFiles[0]!));
    corruptedBlob[corruptedBlob.length - 8]! ^= 0xff;
    writeFileSync(blobFiles[0]!, corruptedBlob);

    const homeD = createTempDir("huma-enc-macD-");
    const repoD = new HumaRepository({ humaHome: homeD });
    await repoD.init({ deviceId: "mac-d", blobThresholdBytes: 1024 });
    await addRemote(repoD, "origin", "cf-r2://huma-vault/team-sync", { passphrase });
    const transportD = createStorageTransport(repoD, "origin", undefined, cfR2Opts);

    await expect(transportD.pull()).rejects.toBeInstanceOf(CiphertextIntegrityError);
  });

  test("supports HUMA_PASSPHRASE and HUMA_ENCRYPTION_KEY env var fallback and secret priority order", async () => {
    const webdav = startMockWebdavServer();
    const davUrl = `webdav://127.0.0.1:${webdav.port}/dav/env-encrypted`;

    const homeA = createTempDir("huma-env-macA-");
    const homeB = createTempDir("huma-env-macB-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });

    await addRemote(repoA, "origin", davUrl);
    await addRemote(repoB, "origin", davUrl);

    // Priority check: explicit > stored credential > HUMA_ENCRYPTION_KEY > HUMA_PASSPHRASE
    process.env.HUMA_PASSPHRASE = "env-passphrase-fallback";
    expect(resolveRemoteEncryptionSecret({ repo: repoA, remoteName: "origin" })).toBe(
      "env-passphrase-fallback",
    );

    const envHexKey = randomBytes(32).toString("hex");
    process.env.HUMA_ENCRYPTION_KEY = envHexKey;
    expect(resolveRemoteEncryptionSecret({ repo: repoA, remoteName: "origin" })).toBe(envHexKey);

    setRemoteEncryptionPassphrase(repoA, "origin", "stored-cred-pass");
    expect(resolveRemoteEncryptionSecret({ repo: repoA, remoteName: "origin" })).toBe("stored-cred-pass");
    expect(
      resolveRemoteEncryptionSecret({
        repo: repoA,
        remoteName: "origin",
        explicitSecret: "cli-flag-pass",
      }),
    ).toBe("cli-flag-pass");
    deleteRemoteEncryptionPassphrase(repoA, "origin");
    delete process.env.HUMA_ENCRYPTION_KEY;

    // End-to-end sync across Device A -> Device B relying purely on HUMA_PASSPHRASE env var!
    process.env.HUMA_PASSPHRASE = "env-only-shared-passphrase-2026";

    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Env Var Passphrase Sync",
      slug: "env-passphrase-sync",
      sourceHarness: "antigravity",
    });
    await repoA.appendTurn("_global", sess.slug, {
      role: "user",
      content: "ENV_ENCRYPTED_TURN_SECRET_5511",
    });
    const blobPayload = new TextEncoder().encode("ENV_ENCRYPTED_BLOB_SECRET_".repeat(80));
    await repoA.writeArtifact("_global", sess.slug, "notes.txt", blobPayload);
    await repoA.commit({ all: true, message: "Push with HUMA_PASSPHRASE" });

    const syncA = await syncWithRemote(repoA, { remoteName: "origin" });
    expect(syncA.push.updated).toBe(true);
    expect(syncA.push.encrypted).toBe(true);

    // Verify stored WebDAV bundle starts with HUMAENC1
    const davBundleEntry = [...webdav.files.entries()].find(([k]) => k.includes("/bundles/"));
    expect(davBundleEntry).toBeDefined();
    expect(hasEncryptionMagic(davBundleEntry![1].bytes)).toBe(true);

    // Device B pulls seamlessly via HUMA_PASSPHRASE
    const pullB = await createStorageTransport(repoB, "origin").pull();
    expect(pullB.updated).toBe(true);
    expect(pullB.encrypted).toBe(true);
    expect(repoB.getSession("_global", "env-passphrase-sync")?.turns[0]?.content).toBe(
      "ENV_ENCRYPTED_TURN_SECRET_5511",
    );

    // Removing HUMA_PASSPHRASE makes subsequent unauthenticated pulls fail clearly
    delete process.env.HUMA_PASSPHRASE;
    const homeC = createTempDir("huma-env-macC-");
    const repoC = new HumaRepository({ humaHome: homeC });
    await repoC.init({ deviceId: "mac-c" });
    await addRemote(repoC, "origin", davUrl);
    await expect(createStorageTransport(repoC, "origin").pull()).rejects.toBeInstanceOf(
      MissingEncryptionKeyError,
    );
  });

  test("zero-migration backward compatibility: pulls legacy unframed raw bundles & blobs from existing bucket", async () => {
    const bucket = createInMemoryBucketStore("cf-r2");
    const homeLegacy = createTempDir("huma-legacy-writer-");
    const homeModern = createTempDir("huma-modern-reader-");

    const repoLegacy = new HumaRepository({ humaHome: homeLegacy });
    const repoModern = new HumaRepository({ humaHome: homeModern });
    await repoLegacy.init({ deviceId: "legacy-mac", blobThresholdBytes: 64 });
    await repoModern.init({ deviceId: "modern-mac", blobThresholdBytes: 64 });

    const sess = await repoLegacy.createSession({
      projectFingerprint: "_global",
      title: "Pre-0.2.1 Legacy Bucket Session",
      slug: "legacy-bucket-session",
      sourceHarness: "antigravity",
    });
    await repoLegacy.appendTurn("_global", sess.slug, {
      role: "user",
      content: "Legacy unencrypted & uncompressed session turn",
    });
    const rawBlobContent = new TextEncoder().encode("LEGACY_RAW_BLOB_PAYLOAD_".repeat(50));
    await repoLegacy.writeArtifact("_global", sess.slug, "legacy.bin", rawBlobContent);
    await repoLegacy.commit({ all: true, message: "Legacy commit" });

    // Push with compression disabled & no encryption to simulate pre-0.2.1 raw unframed R2 objects
    const legacyTransport = new ObjectBundleTransport(
      repoLegacy,
      "origin",
      "cf-r2://legacy-bucket",
      bucket.store,
      { compress: false },
    );
    await legacyTransport.push();

    // Confirm raw objects in bucket have neither HUMAENC1 nor HUMACMP1 magic headers
    for (const [key, entry] of bucket.objects.entries()) {
      if (key.startsWith("bundles/") || key.startsWith("blobs/")) {
        expect(hasEncryptionMagic(entry.bytes)).toBe(false);
        expect(hasCompressionMagic(entry.bytes)).toBe(false);
      }
    }

    // Modern client (default compress: true) pulls transparently with zero migration!
    const modernTransport = new ObjectBundleTransport(
      repoModern,
      "origin",
      "cf-r2://legacy-bucket",
      bucket.store,
    );
    const pullRes = await modernTransport.pull();
    expect(pullRes.updated).toBe(true);
    expect(pullRes.blobsDownloaded).toBe(1);
    expect(repoModern.getSession("_global", "legacy-bucket-session")?.turns[0]?.content).toBe(
      "Legacy unencrypted & uncompressed session turn",
    );
    const restoredArt = repoModern.readArtifact("_global", "legacy-bucket-session", "legacy.bin");
    expect(Buffer.compare(Buffer.from(restoredArt!.content), Buffer.from(rawBlobContent))).toBe(0);
  });
});
