import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, posix } from "node:path";
import {
  getSessionArtifactsRelDir,
  getSessionMetaRelPath,
  HumaRepository,
  parseYamlWithSchema,
  SessionMetaSchema,
  stringifyYaml,
  toRepoAbsPath,
} from "@huma/core";
import {
  addRemote,
  createStorageTransport,
  ObjectBundleTransport,
  PreconditionFailedError,
  type RemoteObjectStore,
  syncWithRemote,
} from "../src/index.ts";

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function createBareGitRemote(): Promise<string> {
  const bareDir = createTempDir("huma-automerge-bare-");
  const proc = Bun.spawn(["git", "init", "--bare", bareDir], { stdout: "pipe", stderr: "pipe" });
  if ((await proc.exited) !== 0) {
    throw new Error(await new Response(proc.stderr).text());
  }
  return bareDir;
}

function createInMemoryObjectStore(): {
  store: RemoteObjectStore;
  objects: Map<string, { bytes: Uint8Array; etag: string }>;
} {
  const objects = new Map<string, { bytes: Uint8Array; etag: string }>();
  let etagCounter = 0;

  const store: RemoteObjectStore = {
    transportKind: "cf-r2",
    supportsConditionalWrite: true,
    async verify() {
      return { ok: true, message: "in-memory R2 ok" };
    },
    async read(key) {
      const hit = objects.get(key);
      if (!hit) return null;
      return { bytes: new Uint8Array(hit.bytes), etag: hit.etag };
    },
    async write(key, bytes, options) {
      const existing = objects.get(key);
      if (options?.ifNoneMatch === "*" && existing) {
        throw new PreconditionFailedError(`Key "${key}" already exists.`);
      }
      if (options?.ifMatch && (!existing || existing.etag !== options.ifMatch)) {
        throw new PreconditionFailedError(`ETag mismatch on "${key}".`);
      }
      etagCounter += 1;
      const etag = `"etag-${etagCounter}"`;
      objects.set(key, { bytes: new Uint8Array(bytes), etag });
      return { etag };
    },
    async exists(key) {
      return objects.has(key);
    },
    async delete(key) {
      objects.delete(key);
    },
  };

  return { store, objects };
}

function setSessionMeta(
  repo: HumaRepository,
  projectFingerprint: string,
  slug: string,
  patch: Partial<{
    title: string;
    tags: string[];
    sourceDevice: string;
    updatedAt: string;
  }>,
): void {
  const abs = toRepoAbsPath(repo.paths, getSessionMetaRelPath(projectFingerprint, slug));
  const current = parseYamlWithSchema(readFileSync(abs, "utf-8"), SessionMetaSchema);
  writeFileSync(abs, stringifyYaml({ ...current, ...patch }), "utf-8");
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("Automatic 3-way conflict reconciliation & device/* healing (ObjectBundle & Git)", () => {
  test("ObjectBundleTransport: 2 machines commit disjoint sessions offline -> auto-merge onto main with zero device fork", async () => {
    const { store } = createInMemoryObjectStore();
    const homeA = createTempDir("huma-obj-disjoint-a-");
    const homeB = createTempDir("huma-obj-disjoint-b-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });

    const transportA = new ObjectBundleTransport(repoA, "origin", "cf-r2://test-bucket", store);
    const transportB = new ObjectBundleTransport(repoB, "origin", "cf-r2://test-bucket", store);

    // Common base
    const baseSess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Base Session",
      slug: "base-session",
      sourceHarness: "antigravity",
    });
    await repoA.appendTurn("_global", baseSess.slug, { role: "user", content: "Initial base" });
    await repoA.commit({ all: true, message: "Base commit" });
    await transportA.push();
    await transportB.pull();

    // Machine A creates Session A offline and pushes
    const sessA = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Machine A Offline Session",
      slug: "session-from-a",
      sourceHarness: "antigravity",
    });
    await repoA.appendTurn("_global", sessA.slug, { role: "user", content: "Work done on Mac A" });
    await repoA.commit({ all: true, message: "Mac A offline session" });
    const pushA = await transportA.push();
    expect(pushA.diverged).toBe(false);

    // Machine B creates Session B offline -> pull() auto-merges cleanly -> push() fast-forwards main!
    const sessB = await repoB.createSession({
      projectFingerprint: "_global",
      title: "Machine B Offline Session",
      slug: "session-from-b",
      sourceHarness: "claude-code",
    });
    await repoB.appendTurn("_global", sessB.slug, { role: "user", content: "Work done on Mac B" });
    await repoB.commit({ all: true, message: "Mac B offline session" });

    const pullB = await transportB.pull();
    expect(pullB.updated).toBe(true);
    expect(pullB.diverged).toBe(false);
    expect(pullB.merged).toBe(true);
    expect(pullB.mergedRefs).toEqual(["origin/main"]);

    const pushB = await transportB.push();
    expect(pushB.updated).toBe(true);
    expect(pushB.diverged).toBe(false);
    expect(pushB.deviceBranchCreated).toBeUndefined();

    // Remote manifest MUST only have refs/heads/main (zero device/* fork!)
    const manifest = (await transportA.readManifest())!;
    expect(Object.keys(manifest.refs).filter((r) => r.startsWith("refs/heads/device/"))).toEqual([]);

    // Machine A pulls fast-forward and sees BOTH sessions!
    const pullA = await transportA.pull();
    expect(pullA.updated).toBe(true);
    expect(pullA.diverged).toBe(false);
    expect(pullA.merged).toBe(false);
    expect(repoA.getSession("_global", "session-from-a")?.turns).toHaveLength(1);
    expect(repoA.getSession("_global", "session-from-b")?.turns).toHaveLength(1);
  });

  test("ObjectBundleTransport: 2 machines concurrently edit SAME session (turns + meta.yaml + .db blob) -> lossless auto-merge + MergeRecord", async () => {
    const { store } = createInMemoryObjectStore();
    const homeA = createTempDir("huma-obj-same-a-");
    const homeB = createTempDir("huma-obj-same-b-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });

    const transportA = new ObjectBundleTransport(repoA, "origin", "cf-r2://same-bucket", store);
    const transportB = new ObjectBundleTransport(repoB, "origin", "cf-r2://same-bucket", store);

    // Shared base session with initial .db blob
    const sess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Shared Antigravity Session",
      slug: "shared-agy",
      sourceHarness: "antigravity",
      tags: ["shared"],
    });
    await repoA.appendTurn("_global", sess.slug, {
      role: "user",
      content: "Turn 1 base",
      createdAt: "2026-12-01T10:00:00.000Z",
    });
    const baseDb = new Uint8Array(256).fill(0x11);
    await repoA.writeArtifact("_global", sess.slug, ".huma-native/antigravity/conversation.db", baseDb);
    setSessionMeta(repoA, "_global", sess.slug, { updatedAt: "2026-12-01T10:00:00.000Z" });
    await repoA.commit({ all: true, message: "Base shared session" });
    await transportA.push();
    await transportB.pull();

    // Machine A edits session (OLDER updatedAt: 11:00) and pushes
    await repoA.appendTurn("_global", sess.slug, {
      role: "assistant",
      sourceDevice: "mac-a",
      content: "Turn from Mac A",
      createdAt: "2026-12-01T11:00:00.000Z",
    });
    const dbFromA = new Uint8Array(300).fill(0x22);
    await repoA.writeArtifact("_global", sess.slug, ".huma-native/antigravity/conversation.db", dbFromA);
    setSessionMeta(repoA, "_global", sess.slug, {
      title: "Title From Mac A",
      tags: ["shared", "from-a"],
      sourceDevice: "mac-a",
      updatedAt: "2026-12-01T11:00:00.000Z",
    });
    await repoA.commit({ all: true, message: "Mac A concurrent edit" });
    await transportA.push();

    // Machine B edits SAME session (NEWER updatedAt: 13:00) with newer .db blob
    await repoB.appendTurn("_global", sess.slug, {
      role: "assistant",
      sourceDevice: "mac-b",
      content: "Turn from Mac B",
      createdAt: "2026-12-01T13:00:00.000Z",
    });
    const dbFromB = new Uint8Array(320).fill(0x77);
    await repoB.writeArtifact("_global", sess.slug, ".huma-native/antigravity/conversation.db", dbFromB);
    setSessionMeta(repoB, "_global", sess.slug, {
      title: "Title From Mac B (Newer)",
      tags: ["shared", "from-b"],
      sourceDevice: "mac-b",
      updatedAt: "2026-12-01T13:00:00.000Z",
    });
    await repoB.commit({ all: true, message: "Mac B concurrent edit" });

    // Machine B pulls -> auto-merges cleanly, then pushes cleanly onto main!
    const pullB = await transportB.pull();
    expect(pullB.updated).toBe(true);
    expect(pullB.diverged).toBe(false);
    expect(pullB.merged).toBe(true);
    expect(pullB.conflictsAutoResolved).toBeGreaterThanOrEqual(2);

    const pushB = await transportB.push();
    expect(pushB.updated).toBe(true);
    expect(pushB.diverged).toBe(false);
    expect(pushB.deviceBranchCreated).toBeUndefined();

    // Machine A pulls fast-forward -> gets BOTH turns, merged meta, NEWER .db blob, and MergeRecord!
    const pullA = await transportA.pull();
    expect(pullA.updated).toBe(true);
    expect(pullA.diverged).toBe(false);

    const finalA = repoA.getSession("_global", sess.slug)!;
    expect(finalA.turns).toHaveLength(3);
    expect(finalA.turns.map((t) => t.content)).toEqual(
      expect.arrayContaining(["Turn 1 base", "Turn from Mac A", "Turn from Mac B"]),
    );
    expect(finalA.meta.tags).toEqual(["from-a", "from-b", "shared"]);
    expect(finalA.meta.title).toBe("Title From Mac B (Newer)");
    expect(finalA.merges).toHaveLength(1);
    expect(finalA.merges[0]!.strategy).toBe("structural");

    // Verify exact newer .db blob payload & RC-4 zero duplicate inline file
    const directDbA = toRepoAbsPath(
      repoA.paths,
      posix.join(getSessionArtifactsRelDir("_global", sess.slug), ".huma-native/antigravity/conversation.db"),
    );
    expect(existsSync(directDbA)).toBe(false);
    expect(existsSync(`${directDbA}.huma-blob.json`)).toBe(true);
    expect(
      repoA.readArtifact("_global", sess.slug, ".huma-native/antigravity/conversation.db")?.content,
    ).toEqual(dbFromB);
  });

  test("ObjectBundleTransport: existing remote device/other/main branch auto-folds cleanly into main on pull()", async () => {
    const { store } = createInMemoryObjectStore();
    const homeA = createTempDir("huma-obj-fold-a-");
    const homeB = createTempDir("huma-obj-fold-b-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    await repoB.init({ deviceId: "other", blobThresholdBytes: 128 });

    const transportA = new ObjectBundleTransport(repoA, "origin", "cf-r2://fold-bucket", store);
    const transportB = new ObjectBundleTransport(repoB, "origin", "cf-r2://fold-bucket", store);

    // Base commit
    const baseSess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Base",
      slug: "base-fold",
    });
    await repoA.appendTurn("_global", baseSess.slug, { role: "user", content: "Base turn" });
    await repoA.commit({ all: true, message: "Base" });
    await transportA.push();
    await transportB.pull();

    // Simulate v0.2.4 divergence: A advances main, B pushes directly without pulling -> creates device/other/main!
    await repoA.appendTurn("_global", baseSess.slug, { role: "assistant", content: "Main advance on A" });
    await repoA.commit({ all: true, message: "A advances main" });
    await transportA.push();

    const sessOther = await repoB.createSession({
      projectFingerprint: "_global",
      title: "Legacy Diverged Session",
      slug: "legacy-other",
    });
    const otherBlob = new Uint8Array(256).fill(0x9a);
    await repoB.writeArtifact("_global", sessOther.slug, "legacy.db", otherBlob);
    await repoB.commit({ all: true, message: "Legacy commit on other" });
    const forkedPush = await transportB.push();
    expect(forkedPush.diverged).toBe(true);
    expect(forkedPush.deviceBranchCreated).toBe("device/other/main");

    // Machine A runs pull() -> automatically downloads blobs and folds origin/device/other/main into main!
    const pullA = await transportA.pull();
    expect(pullA.updated).toBe(true);
    expect(pullA.diverged).toBe(false);
    expect(pullA.merged).toBe(true);
    expect(pullA.mergedRefs).toEqual(["origin/device/other/main"]);
    expect(pullA.blobsDownloaded).toBe(1);

    // Machine A now has BOTH sessions AND the blob from device/other/main directly on main!
    expect(repoA.getSession("_global", "legacy-other")).not.toBeNull();
    expect(repoA.readArtifact("_global", "legacy-other", "legacy.db")?.content).toEqual(otherBlob);

    // Machine A pushes healed main -> Machine B pulls and fast-forwards cleanly back onto main!
    const pushHealed = await transportA.push();
    expect(pushHealed.diverged).toBe(false);
    const pullBHealed = await transportB.pull();
    expect(pullBHealed.updated).toBe(true);
    expect(pullBHealed.diverged).toBe(false);
    expect(pullBHealed.merged).toBe(false);
    expect(repoB.getSession("_global", "base-fold")?.turns).toHaveLength(2);
    expect(repoB.getSession("_global", "legacy-other")).not.toBeNull();
  }, 20_000);

  test("GitStorageTransport (bare Git): 2-machine disjoint sync, same-session conflict merge, and device/* auto-fold", async () => {
    const bareRemote = await createBareGitRemote();
    const homeA = createTempDir("huma-git-auto-a-");
    const homeB = createTempDir("huma-git-auto-b-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    await repoB.init({ deviceId: "mac-b", blobThresholdBytes: 128 });

    await addRemote(repoA, "origin", bareRemote);
    await addRemote(repoB, "origin", bareRemote);

    // 1. Base session pushed by A, joined by B
    const shared = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Bare Git Shared",
      slug: "bare-shared",
      tags: ["init"],
    });
    await repoA.appendTurn("_global", shared.slug, {
      role: "user",
      content: "Base turn",
      createdAt: "2026-12-01T10:00:00.000Z",
    });
    setSessionMeta(repoA, "_global", shared.slug, { updatedAt: "2026-12-01T10:00:00.000Z" });
    await repoA.commit({ all: true, message: "Base bare commit" });
    await syncWithRemote(repoA, { remoteName: "origin" });
    await syncWithRemote(repoB, { remoteName: "origin" });

    // 2. Concurrent edits to BOTH a disjoint session AND the same session (turns + meta + .db blob)
    const sessAOnly = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Only On A",
      slug: "only-on-a",
    });
    await repoA.appendTurn("_global", sessAOnly.slug, { role: "user", content: "Disjoint A" });
    await repoA.appendTurn("_global", shared.slug, {
      role: "assistant",
      sourceDevice: "mac-a",
      content: "Concurrent A turn",
      createdAt: "2026-12-01T11:00:00.000Z",
    });
    const dbA = new Uint8Array(240).fill(0x31);
    await repoA.writeArtifact("_global", shared.slug, "state.db", dbA);
    setSessionMeta(repoA, "_global", shared.slug, {
      title: "Older Git Title",
      tags: ["init", "git-a"],
      sourceDevice: "mac-a",
      updatedAt: "2026-12-01T11:00:00.000Z",
    });
    await repoA.commit({ all: true, message: "Mac A concurrent bare edits" });
    await syncWithRemote(repoA, { remoteName: "origin" });

    const sessBOnly = await repoB.createSession({
      projectFingerprint: "_global",
      title: "Only On B",
      slug: "only-on-b",
    });
    await repoB.appendTurn("_global", sessBOnly.slug, { role: "user", content: "Disjoint B" });
    await repoB.appendTurn("_global", shared.slug, {
      role: "assistant",
      sourceDevice: "mac-b",
      content: "Concurrent B turn",
      createdAt: "2026-12-01T12:30:00.000Z",
    });
    const dbB = new Uint8Array(260).fill(0x55);
    await repoB.writeArtifact("_global", shared.slug, "state.db", dbB);
    setSessionMeta(repoB, "_global", shared.slug, {
      title: "Newer Git Title",
      tags: ["init", "git-b"],
      sourceDevice: "mac-b",
      updatedAt: "2026-12-01T12:30:00.000Z",
    });
    await repoB.commit({ all: true, message: "Mac B concurrent bare edits" });

    // Machine B runs syncWithRemote -> auto-merges cleanly onto main & pushes with ZERO device fork!
    const syncB = await syncWithRemote(repoB, { remoteName: "origin" });
    expect(syncB.diverged).toBe(false);
    expect(syncB.merged).toBe(true);
    expect(syncB.pull.merged).toBe(true);
    expect(syncB.pull.mergedRefs).toEqual(["origin/main"]);
    expect(syncB.push.updated).toBe(true);
    expect(syncB.push.diverged).toBe(false);
    expect(syncB.deviceBranchCreated).toBeUndefined();

    // Machine A pulls fast-forward and sees BOTH disjoint sessions + merged shared session + newer .db + MergeRecord!
    const pullA = await createStorageTransport(repoA, "origin").pull();
    expect(pullA.updated).toBe(true);
    expect(pullA.diverged).toBe(false);
    expect(repoA.getSession("_global", "only-on-a")).not.toBeNull();
    expect(repoA.getSession("_global", "only-on-b")).not.toBeNull();

    const mergedSharedA = repoA.getSession("_global", shared.slug)!;
    expect(mergedSharedA.turns).toHaveLength(3);
    expect(mergedSharedA.meta.tags).toEqual(["git-a", "git-b", "init"]);
    expect(mergedSharedA.meta.title).toBe("Newer Git Title");
    expect(mergedSharedA.merges).toHaveLength(1);
    expect(repoA.readArtifact("_global", shared.slug, "state.db")?.content).toEqual(dbB);

    // 3. Existing remote device/mac-b/main branch auto-folds cleanly into main on Machine A pull()
    await repoA.appendTurn("_global", sessAOnly.slug, { role: "assistant", content: "A main ahead" });
    await repoA.commit({ all: true, message: "A advances main" });
    await createStorageTransport(repoA, "origin").push();

    const sessFork = await repoB.createSession({
      projectFingerprint: "_global",
      title: "Legacy Bare Fork",
      slug: "legacy-bare-fork",
    });
    await repoB.appendTurn("_global", sessFork.slug, { role: "user", content: "Forked turn" });
    await repoB.commit({ all: true, message: "B legacy fork" });
    const forkPush = await createStorageTransport(repoB, "origin").push();
    expect(forkPush.diverged).toBe(true);
    expect(forkPush.deviceBranchCreated).toBe("device/mac-b/main");

    const healPullA = await createStorageTransport(repoA, "origin").pull();
    expect(healPullA.updated).toBe(true);
    expect(healPullA.diverged).toBe(false);
    expect(healPullA.merged).toBe(true);
    expect(healPullA.mergedRefs).toEqual(["origin/device/mac-b/main"]);
    expect(repoA.getSession("_global", "legacy-bare-fork")?.turns).toHaveLength(1);
  }, 20_000);

  test("ObjectBundleTransport: autoMerge=false and dirty working tree safely preserve uncommitted work without auto-merging", async () => {
    const { store } = createInMemoryObjectStore();
    const homeA = createTempDir("huma-obj-guard-a-");
    const homeB = createTempDir("huma-obj-guard-b-");
    const repoA = new HumaRepository({ humaHome: homeA });
    const repoB = new HumaRepository({ humaHome: homeB });
    await repoA.init({ deviceId: "mac-a" });
    await repoB.init({ deviceId: "mac-b" });

    const transportA = new ObjectBundleTransport(repoA, "origin", "cf-r2://guard-bucket", store);
    const transportB = new ObjectBundleTransport(repoB, "origin", "cf-r2://guard-bucket", store);

    const baseSess = await repoA.createSession({
      projectFingerprint: "_global",
      title: "Guard Base",
      slug: "guard-base",
    });
    await repoA.commit({ all: true, message: "Base" });
    await transportA.push();
    await transportB.pull();

    // Diverge A and B
    await repoA.appendTurn("_global", baseSess.slug, { role: "user", content: "A turn" });
    await repoA.commit({ all: true, message: "A commit" });
    await transportA.push();

    await repoB.appendTurn("_global", baseSess.slug, { role: "user", content: "B turn" });
    await repoB.commit({ all: true, message: "B commit" });

    // 1. autoMerge: false returns diverged: true without merging
    const pullNoAuto = await transportB.pull({ autoMerge: false });
    expect(pullNoAuto.diverged).toBe(true);
    expect(pullNoAuto.merged).toBe(false);
    expect(repoB.getSession("_global", baseSess.slug)?.turns).toHaveLength(1);

    // 2. Dirty working tree safely skips auto-merge without losing uncommitted local edit
    const dirtyContext = "# Uncommitted work on B\n";
    await repoB.updateContext("_global", baseSess.slug, dirtyContext);
    const pullDirty = await transportB.pull();
    expect(pullDirty.diverged).toBe(true);
    expect(pullDirty.merged).toBe(false);
    expect(repoB.getSession("_global", baseSess.slug)?.context).toBe(dirtyContext);
    expect(await repoB.git.isMergeInProgress()).toBe(false);
  });
});
