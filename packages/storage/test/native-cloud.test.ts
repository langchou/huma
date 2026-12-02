import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HumaRepository, shortHash } from "@huma/core";
import {
  addRemote,
  createStorageTransport,
  setRemoteUrl,
  syncWithRemote,
} from "../src/index.ts";

const tempDirs: string[] = [];
const activeServers: Array<{ stop: (closeActive?: boolean) => void }> = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

/**
 * In-process RFC 4918 WebDAV server with Basic Auth, MKCOL parent enforcement,
 * and real ETag / If-Match / If-None-Match (HTTP 412) atomic concurrency semantics.
 */
function startMockWebdavServer(auth: { username: string; password: string }) {
  const dirs = new Set<string>(["/", "/dav"]);
  const files = new Map<string, { bytes: Uint8Array; etag: string }>();
  const expectedAuth = `Basic ${Buffer.from(`${auth.username}:${auth.password}`).toString("base64")}`;
  let etagCounter = 0;
  let preconditionConflictsTriggered = 0;

  const parentDir = (p: string) => {
    const idx = p.lastIndexOf("/");
    return idx <= 0 ? "/" : p.slice(0, idx);
  };

  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    async fetch(req) {
      if (req.headers.get("authorization") !== expectedAuth) {
        return new Response("Unauthorized", {
          status: 401,
          headers: { "WWW-Authenticate": 'Basic realm="WebDAV"' },
        });
      }

      const url = new URL(req.url);
      const path = decodeURIComponent(url.pathname).replace(/\/+$/, "") || "/";
      const method = req.method.toUpperCase();

      if (method === "PROPFIND") {
        if (dirs.has(path) || files.has(path)) {
          return new Response("<multistatus/>", { status: 207 });
        }
        return new Response("Not Found", { status: 404 });
      }

      if (method === "MKCOL") {
        if (dirs.has(path)) {
          return new Response("Already exists", { status: 405 });
        }
        if (!dirs.has(parentDir(path))) {
          return new Response("Missing parent", { status: 409 });
        }
        dirs.add(path);
        return new Response(null, { status: 201 });
      }

      if (method === "GET") {
        const entry = files.get(path);
        if (!entry) return new Response("Not Found", { status: 404 });
        return new Response(entry.bytes, {
          status: 200,
          headers: { ETag: entry.etag },
        });
      }

      if (method === "HEAD") {
        const entry = files.get(path);
        if (!entry) return new Response(null, { status: 404 });
        return new Response(null, {
          status: 200,
          headers: { ETag: entry.etag, "Content-Length": String(entry.bytes.byteLength) },
        });
      }

      if (method === "PUT") {
        if (!dirs.has(parentDir(path))) {
          return new Response("Parent collection does not exist", { status: 409 });
        }
        const existing = files.get(path);
        const ifNoneMatch = req.headers.get("if-none-match");
        const ifMatch = req.headers.get("if-match");

        if (ifNoneMatch === "*" && existing) {
          preconditionConflictsTriggered += 1;
          return new Response("Already exists", { status: 412 });
        }
        if (ifMatch && (!existing || existing.etag !== ifMatch)) {
          preconditionConflictsTriggered += 1;
          return new Response("ETag mismatch", { status: 412 });
        }

        const bytes = new Uint8Array(await req.arrayBuffer());
        etagCounter += 1;
        const etag = `"v${etagCounter}-${shortHash(bytes, 8)}"`;
        files.set(path, { bytes, etag });
        return new Response(null, {
          status: existing ? 204 : 201,
          headers: { ETag: etag },
        });
      }

      if (method === "DELETE") {
        if (!files.has(path) && !dirs.has(path)) {
          return new Response("Not Found", { status: 404 });
        }
        files.delete(path);
        dirs.delete(path);
        return new Response(null, { status: 204 });
      }

      return new Response("Method Not Allowed", { status: 405 });
    },
  });

  activeServers.push(server);
  return {
    port: server.port,
    files,
    dirs,
    getPreconditionConflicts: () => preconditionConflictsTriggered,
  };
}

/**
 * In-process S3-compatible HTTP server speaking path-style S3 REST + SigV4 header validation
 * so we exercise real `Bun.S3Client` end-to-end without external cloud services.
 */
function startMockS3Server(expectedAccessKey: string) {
  const objects = new Map<string, { bytes: Uint8Array; etag: string }>();
  let sawSigV4Header = false;

  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    async fetch(req) {
      const auth = req.headers.get("authorization") ?? "";
      if (auth.startsWith("AWS4-HMAC-SHA256") && auth.includes(`Credential=${expectedAccessKey}/`)) {
        sawSigV4Header = true;
      } else {
        return new Response("<Error><Code>AccessDenied</Code></Error>", { status: 403 });
      }

      const url = new URL(req.url);
      const pathParts = url.pathname.replace(/^\/+/, "").split("/");
      const bucket = pathParts[0] ?? "";
      const key = pathParts.slice(1).map((s) => decodeURIComponent(s)).join("/");
      const method = req.method.toUpperCase();

      // ListObjectsV2: GET /<bucket>?list-type=2
      if (method === "GET" && (!key || url.searchParams.has("list-type"))) {
        const prefix = url.searchParams.get("prefix") ?? "";
        const matching: Array<{ key: string; size: number; etag: string }> = [];
        for (const [fullKey, obj] of objects.entries()) {
          const [b, ...rest] = fullKey.split("/");
          const k = rest.join("/");
          if (b === bucket && k.startsWith(prefix)) {
            matching.push({ key: k, size: obj.bytes.byteLength, etag: obj.etag });
          }
        }
        const contentsXml = matching
          .map(
            (m) =>
              `<Contents><Key>${m.key}</Key><Size>${m.size}</Size><ETag>${m.etag}</ETag></Contents>`,
          )
          .join("");
        const xml = `<?xml version="1.0" encoding="UTF-8"?><ListBucketResult><Name>${bucket}</Name><KeyCount>${matching.length}</KeyCount><IsTruncated>false</IsTruncated>${contentsXml}</ListBucketResult>`;
        return new Response(xml, {
          status: 200,
          headers: { "Content-Type": "application/xml" },
        });
      }

      const storeKey = `${bucket}/${key}`;

      if (method === "PUT") {
        const bytes = new Uint8Array(await req.arrayBuffer());
        const etag = `"${shortHash(bytes, 16)}"`;
        objects.set(storeKey, { bytes, etag });
        return new Response(null, { status: 200, headers: { ETag: etag } });
      }

      if (method === "GET") {
        const obj = objects.get(storeKey);
        if (!obj) {
          return new Response("<Error><Code>NoSuchKey</Code></Error>", { status: 404 });
        }
        return new Response(obj.bytes, { status: 200, headers: { ETag: obj.etag } });
      }

      if (method === "HEAD") {
        const obj = objects.get(storeKey);
        if (!obj) {
          return new Response(null, { status: 404 });
        }
        return new Response(null, {
          status: 200,
          headers: { ETag: obj.etag, "Content-Length": String(obj.bytes.byteLength) },
        });
      }

      if (method === "DELETE") {
        objects.delete(storeKey);
        return new Response(null, { status: 204 });
      }

      return new Response("Not Implemented", { status: 501 });
    },
  });

  activeServers.push(server);
  return {
    port: server.port,
    objects,
    sawSigV4: () => sawSigV4Header,
  };
}

afterEach(() => {
  while (activeServers.length > 0) {
    activeServers.pop()!.stop(true);
  }
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("Native Zero-rclone Cloud Transports (WebDAV + S3/R2)", () => {
  test("Native WebDAV transport handles auth isolation, auto-MKCOL, ETag CAS, large blobs, and divergence auto-fork", async () => {
    const webdav = startMockWebdavServer({ username: "jonty", password: "app-password-99" });

    const homeA = createTempDir("huma-dav-macA-");
    const homeB = createTempDir("huma-dav-macB-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 64 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 64 });

    // Embedded credentials in URL must be stripped from config.json and isolated into credentials.json (0600)
    const addedA = await addRemote(
      repoA,
      "origin",
      `webdav://jonty:app-password-99@127.0.0.1:${webdav.port}/dav/huma`,
    );
    expect(addedA.kind).toBe("webdav");
    expect(addedA.url).toBe(`webdav://127.0.0.1:${webdav.port}/dav/huma`);
    expect(addedA.hasStoredCredentials).toBe(true);
    expect(readFileSync(repoA.paths.configPath, "utf-8")).not.toContain("app-password-99");
    expect(statSync(repoA.paths.credentialsPath).mode & 0o777).toBe(0o600);

    // Explicit options auth on Device B
    await addRemote(repoB, "origin", `webdav://127.0.0.1:${webdav.port}/dav/huma`, {
      username: "jonty",
      password: "app-password-99",
    });

    // Wrong password must fail verify()
    await addRemote(repoA, "badauth", `webdav://127.0.0.1:${webdav.port}/dav/huma`, {
      username: "jonty",
      password: "wrong",
    });
    expect((await createStorageTransport(repoA, "badauth").verify()).ok).toBe(false);

    const transportA = createStorageTransport(repoA, "origin");
    const transportB = createStorageTransport(repoB, "origin");
    expect((await transportA.verify()).ok).toBe(true);

    // Mac A writes session + turn + large blob + checkpoint and pushes over native WebDAV
    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "WebDAV Native Sync",
      slug: "webdav-native-sync",
      sourceHarness: "antigravity",
    });
    await repoA.appendTurn("_global", sess.slug, { role: "user", content: "Hello Jianguoyun / NAS WebDAV!" });
    const bigBlob = new TextEncoder().encode("WEBDAV-BLOB-CONTENT-".repeat(10));
    await repoA.writeArtifact("_global", sess.slug, "report.pdf", bigBlob, { mimeType: "application/pdf" });
    await repoA.commit({ all: true, message: "Mac A WebDAV push" });
    await repoA.checkpoint({ name: "dav-v1", message: "WebDAV checkpoint 1" });

    const pushA1 = await transportA.push();
    expect(pushA1.transportKind).toBe("webdav");
    expect(pushA1.updated).toBe(true);
    expect(pushA1.manifestGeneration).toBe(1);
    expect(pushA1.blobsUploaded).toBe(1);
    // Native ETag conditional write used -> zero advisory lock file created!
    expect(webdav.files.has("/dav/huma/locks/sync.lock.json")).toBe(false);
    expect(webdav.files.has("/dav/huma/manifest.json")).toBe(true);

    // Mac B joins directly with plain pull() (auto-adopts remote history without manual git reset!)
    const pullB1 = await transportB.pull();
    expect(pullB1.updated).toBe(true);
    expect(pullB1.diverged).toBe(false);
    expect(pullB1.blobsDownloaded).toBe(1);
    expect(repoB.getSession("_global", "webdav-native-sync")?.turns).toHaveLength(1);
    expect(repoB.readArtifact("_global", "webdav-native-sync", "report.pdf")?.content.byteLength).toBe(
      bigBlob.byteLength,
    );

    // Mac B pushes incremental turn -> Mac A fast-forwards
    await repoB.appendTurn("_global", sess.slug, { role: "assistant", content: "WebDAV reply from Mac B" });
    await repoB.commit({ all: true, message: "Mac B turn 2" });
    const pushB2 = await transportB.push();
    expect(pushB2.manifestGeneration).toBe(2);

    const pullA2 = await transportA.pull();
    expect(pullA2.updated).toBe(true);
    expect(repoA.getSession("_global", "webdav-native-sync")?.turns).toHaveLength(2);

    // Concurrent divergence on WebDAV with autoMerge disabled -> Mac B auto-forks to device/mac-b/main
    await repoA.appendTurn("_global", sess.slug, { role: "user", content: "Offline edit A" });
    await repoA.commit({ all: true, message: "Offline A" });
    await transportA.push();

    await repoB.appendTurn("_global", sess.slug, { role: "user", content: "Offline edit B" });
    await repoB.commit({ all: true, message: "Offline B" });
    const syncB = await syncWithRemote(repoB, { remoteName: "origin", autoMerge: false });
    expect(syncB.diverged).toBe(true);
    expect(syncB.deviceBranchCreated).toBe("device/mac-b/main");
  });

  test("Native S3 / R2 transport via Bun.S3Client syncs multi-device sessions, blobs, divergence, and hot-switches from WebDAV", async () => {
    const s3 = startMockS3Server("AKIA_SGIT_TEST");
    const endpoint = `http://127.0.0.1:${s3.port}`;

    const homeA = createTempDir("huma-s3-macA-");
    const homeB = createTempDir("huma-s3-macB-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 64 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 64 });

    const addedA = await addRemote(repoA, "origin", "r2://huma-sessions/work", {
      accessKeyId: "AKIA_SGIT_TEST",
      secretAccessKey: "super-secret-r2-key",
      endpoint,
      region: "auto",
    });
    expect(addedA.kind).toBe("s3");
    expect(addedA.hasStoredCredentials).toBe(true);
    expect(readFileSync(repoA.paths.configPath, "utf-8")).not.toContain("super-secret-r2-key");

    await addRemote(repoB, "origin", "r2://huma-sessions/work", {
      accessKeyId: "AKIA_SGIT_TEST",
      secretAccessKey: "super-secret-r2-key",
      endpoint,
      region: "auto",
    });

    const transportA = createStorageTransport(repoA, "origin");
    const transportB = createStorageTransport(repoB, "origin");

    const ver = await transportA.verify();
    expect(ver.ok).toBe(true);
    expect(s3.sawSigV4()).toBe(true);

    // Mac A pushes session + large blob + checkpoint to S3/R2
    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Cloudflare R2 Native Sync",
      slug: "r2-native-sync",
      sourceHarness: "antigravity",
    });
    await repoA.appendTurn("_global", sess.slug, { role: "user", content: "Zero rclone R2 sync!" });
    const blobBytes = new TextEncoder().encode("R2-BINARY-BLOB-".repeat(12));
    await repoA.writeArtifact("_global", sess.slug, "arch.png", blobBytes, { mimeType: "image/png" });
    await repoA.commit({ all: true, message: "Mac A R2 push" });
    await repoA.checkpoint({ name: "r2-v1", message: "R2 checkpoint" });

    const pushA = await transportA.push();
    expect(pushA.transportKind).toBe("s3");
    expect(pushA.updated).toBe(true);
    expect(pushA.manifestGeneration).toBe(1);
    expect(pushA.blobsUploaded).toBe(1);
    expect(s3.objects.has("huma-sessions/work/manifest.json")).toBe(true);
    expect(s3.objects.has("huma-sessions/work/locks/sync.lock.json")).toBe(false);

    // Mac B joins directly with plain pull() (auto-adopts remote R2 history cleanly!)
    const pullB1 = await transportB.pull();
    expect(pullB1.updated).toBe(true);
    expect(pullB1.diverged).toBe(false);
    expect(pullB1.blobsDownloaded).toBe(1);

    expect(repoB.getSession("_global", "r2-native-sync")?.turns).toHaveLength(1);
    expect(repoB.readArtifact("_global", "r2-native-sync", "arch.png")?.content.byteLength).toBe(
      blobBytes.byteLength,
    );

    // Mac B pushes turn 2 -> Mac A fast-forwards
    await repoB.appendTurn("_global", sess.slug, { role: "assistant", content: "Pulled & replied via Bun.S3Client!" });
    await repoB.commit({ all: true, message: "Mac B R2 turn 2" });
    expect((await transportB.push()).manifestGeneration).toBe(2);

    const pullA = await transportA.pull();
    expect(pullA.updated).toBe(true);
    expect(repoA.getSession("_global", "r2-native-sync")?.turns).toHaveLength(2);

    // Hot-switch origin from R2 -> WebDAV in one command!
    const webdav = startMockWebdavServer({ username: "u", password: "p" });
    const switched = await setRemoteUrl(
      repoA,
      "origin",
      `webdav://127.0.0.1:${webdav.port}/dav/migrated`,
      { username: "u", password: "p" },
    );
    expect(switched.kind).toBe("webdav");
    const davPush = await createStorageTransport(repoA, "origin").push();
    expect(davPush.transportKind).toBe("webdav");
    expect(davPush.updated).toBe(true);
  });
});
