import { afterEach, describe, expect, test } from "bun:test";
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, posix } from "node:path";
import {
  getProjectMetaRelPath,
  getSessionArtifactsRelDir,
  getSessionContextRelPath,
  getSessionMergesRelDir,
  getSessionMetaRelPath,
  getSessionTurnsRelDir,
  HumaRepository,
  MergeRecordSchema,
  parseYamlWithSchema,
  ProjectMetaSchema,
  reconcileBranches,
  RepoConfigSchema,
  SessionMetaSchema,
  stringifyYaml,
  toRepoAbsPath,
} from "../src/index.ts";

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function assertNoConflictMarkersInRepo(repoDir: string): void {
  const scan = (dir: string) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (entry.name === ".git") continue;
      const abs = join(dir, entry.name);
      if (entry.isDirectory()) {
        scan(abs);
      } else if (entry.isFile()) {
        if (/\.(json|ya?ml|md|txt|gitattributes)$/i.test(entry.name)) {
          const text = readFileSync(abs, "utf-8");
          expect(text).not.toContain("<<<<<<<");
          expect(text).not.toContain("=======");
          expect(text).not.toContain(">>>>>>>");
        }
      }
    }
  };
  scan(repoDir);
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("Lossless Structural 3-Way Merge Engine (reconcileBranches)", () => {
  test("merges disjoint sessions automatically with zero conflicts and a 2-parent merge commit", async () => {
    const home = createTempDir("huma-merge-disjoint-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a" });

    // Branch off before adding disjoint sessions
    await repo.createBranch("other-machine", { checkout: false });

    const sessA = await repo.createSession({
      projectFingerprint: "_global",
      title: "Session A on Main",
      slug: "session-a",
      sourceHarness: "antigravity",
    });
    await repo.appendTurn("_global", sessA.slug, { role: "user", content: "Hello from A" });
    await repo.commit({ all: true, message: "Add session A" });

    await repo.switchBranch("other-machine");
    const sessB = await repo.createSession({
      projectFingerprint: "_global",
      title: "Session B on Other",
      slug: "session-b",
      sourceHarness: "claude-code",
    });
    await repo.appendTurn("_global", sessB.slug, { role: "user", content: "Hello from B" });
    await repo.commit({ all: true, message: "Add session B" });

    await repo.switchBranch("main");
    const res = await reconcileBranches(repo, "other-machine");

    expect(res.status).toBe("merged");
    expect(res.merged).toBe(true);
    expect(res.skippedDirty).toBe(false);
    expect(res.mergeCommit).toBeTruthy();

    // Verify 2-parent Git merge commit
    const log = await repo.git.log({ limit: 1 });
    expect(log[0]!.parents).toHaveLength(2);
    expect(log[0]!.parents).toContain(res.oursCommit);
    expect(log[0]!.parents).toContain(res.theirsCommit);

    // Both sessions exist intact
    expect(repo.getSession("_global", "session-a")?.turns).toHaveLength(1);
    expect(repo.getSession("_global", "session-b")?.turns).toHaveLength(1);
    expect((await repo.git.status()).isClean).toBe(true);
    assertNoConflictMarkersInRepo(repo.paths.repoDir);
  });

  test("resolves concurrent turns, meta.yaml union + timestamp fields, project.yaml union, and writes MergeRecord JSON", async () => {
    const home = createTempDir("huma-merge-meta-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a" });

    const projFp = "git-mergeproj1234";
    const sess = await repo.createSession({
      projectFingerprint: projFp,
      title: "Base Session Title",
      slug: "shared-session",
      sourceHarness: "antigravity",
      tags: ["base"],
      metadata: { origin: "base", shared: "base" },
    });
    await repo.appendTurn(projFp, sess.slug, {
      role: "user",
      content: "Base turn 1",
      createdAt: "2026-12-01T10:00:00.000Z",
    });
    const baseMetaPath = toRepoAbsPath(repo.paths, getSessionMetaRelPath(projFp, sess.slug));
    const baseProjPath = toRepoAbsPath(repo.paths, getProjectMetaRelPath(projFp));

    // Pin deterministic base timestamps
    const baseMeta = parseYamlWithSchema(readFileSync(baseMetaPath, "utf-8"), SessionMetaSchema);
    writeFileSync(
      baseMetaPath,
      stringifyYaml({
        ...baseMeta,
        createdAt: "2026-12-01T10:00:00.000Z",
        updatedAt: "2026-12-01T10:00:00.000Z",
      }),
      "utf-8",
    );
    const baseProj = parseYamlWithSchema(readFileSync(baseProjPath, "utf-8"), ProjectMetaSchema);
    writeFileSync(
      baseProjPath,
      stringifyYaml({
        ...baseProj,
        name: "Base Project",
        gitRootCommit: null,
        gitRemoteUrl: null,
        harnesses: ["antigravity"],
        createdAt: "2026-12-01T09:00:00.000Z",
        updatedAt: "2026-12-01T10:00:00.000Z",
      }),
      "utf-8",
    );
    const baseCommitRes = await repo.commit({ all: true, message: "Base shared session" });

    await repo.createBranch("device-b", { checkout: false });

    // Side A (ours, older updatedAt: 11:00)
    await repo.appendTurn(projFp, sess.slug, {
      role: "assistant",
      sourceDevice: "mac-a",
      content: "Reply from Mac A",
      createdAt: "2026-12-01T11:00:00.000Z",
    });
    const metaA = parseYamlWithSchema(readFileSync(baseMetaPath, "utf-8"), SessionMetaSchema);
    writeFileSync(
      baseMetaPath,
      stringifyYaml({
        ...metaA,
        title: "Mac A Older Title",
        sourceDevice: "mac-a",
        codeCommitSha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        codeBranch: "feat/a",
        tags: ["base", "mac-a-tag"],
        metadata: { origin: "base", shared: "from-a", onlyA: true },
        createdAt: "2026-12-01T10:00:00.000Z",
        updatedAt: "2026-12-01T11:00:00.000Z",
      }),
      "utf-8",
    );
    const projA = parseYamlWithSchema(readFileSync(baseProjPath, "utf-8"), ProjectMetaSchema);
    writeFileSync(
      baseProjPath,
      stringifyYaml({
        ...projA,
        name: "Project Name Older",
        gitRootCommit: "1111111111111111111111111111111111111111",
        gitRemoteUrl: null,
        harnesses: ["antigravity", "claude-code"],
        createdAt: "2026-12-01T09:00:00.000Z",
        updatedAt: "2026-12-01T11:00:00.000Z",
      }),
      "utf-8",
    );
    await repo.commit({ all: true, message: "Mac A edits" });

    // Side B (theirs, newer updatedAt: 12:00)
    await repo.switchBranch("device-b");
    await repo.appendTurn(projFp, sess.slug, {
      role: "assistant",
      sourceDevice: "mac-b",
      content: "Reply from Mac B",
      createdAt: "2026-12-01T12:00:00.000Z",
    });
    const metaB = parseYamlWithSchema(readFileSync(baseMetaPath, "utf-8"), SessionMetaSchema);
    writeFileSync(
      baseMetaPath,
      stringifyYaml({
        ...metaB,
        title: "Mac B Newer Title",
        sourceDevice: "mac-b",
        codeCommitSha: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        codeBranch: "feat/b",
        tags: ["base", "mac-b-tag"],
        metadata: { origin: "base", shared: "from-b", onlyB: 42 },
        createdAt: "2026-12-01T09:30:00.000Z", // earlier createdAt!
        updatedAt: "2026-12-01T12:00:00.000Z",
      }),
      "utf-8",
    );
    const projB = parseYamlWithSchema(readFileSync(baseProjPath, "utf-8"), ProjectMetaSchema);
    writeFileSync(
      baseProjPath,
      stringifyYaml({
        ...projB,
        name: "Project Name Newer",
        gitRootCommit: null,
        gitRemoteUrl: "https://github.com/example/merged-repo",
        harnesses: ["antigravity", "codex"],
        createdAt: "2026-12-01T08:30:00.000Z", // earlier createdAt!
        updatedAt: "2026-12-01T12:00:00.000Z",
      }),
      "utf-8",
    );
    await repo.commit({ all: true, message: "Mac B edits" });

    // Switch back to main and run structural 3-way merge
    await repo.switchBranch("main");
    const res = await reconcileBranches(repo, "device-b");

    expect(res.status).toBe("merged");
    expect(res.merged).toBe(true);
    expect(res.baseCommit).toBe(baseCommitRes.sha);
    expect(res.conflictsResolved).toBeGreaterThanOrEqual(2);
    expect(res.mergeRecordsWritten).toHaveLength(1);
    expect(res.mergeRecordsWritten[0]).toMatch(
      new RegExp(`^projects/${projFp}/sessions/${sess.slug}/merges/\\d{8}T\\d{6}Z_[a-f0-9]{8}\\.json$`),
    );

    // Verify ProjectMeta union + non-null preference + newer name + timestamps
    const mergedProj = repo.getProject(projFp)!;
    expect(mergedProj.harnesses).toEqual(["antigravity", "claude-code", "codex"]);
    expect(mergedProj.name).toBe("Project Name Newer");
    expect(mergedProj.gitRootCommit).toBe("1111111111111111111111111111111111111111");
    expect(mergedProj.gitRemoteUrl).toBe("https://github.com/example/merged-repo");
    expect(mergedProj.createdAt).toBe("2026-12-01T08:30:00.000Z");
    expect(mergedProj.updatedAt).toBe("2026-12-01T12:00:00.000Z");

    // Verify SessionMeta union + shallow metadata merge + newer fields + lossless turns
    const mergedSess = repo.getSession(projFp, sess.slug)!;
    expect(mergedSess.turns).toHaveLength(3);
    expect(mergedSess.turns.map((t) => t.content)).toEqual(
      expect.arrayContaining(["Base turn 1", "Reply from Mac A", "Reply from Mac B"]),
    );
    expect(mergedSess.meta.tags).toEqual(["base", "mac-a-tag", "mac-b-tag"]);
    expect(mergedSess.meta.metadata).toEqual({
      origin: "base",
      shared: "from-b",
      onlyA: true,
      onlyB: 42,
    });
    expect(mergedSess.meta.title).toBe("Mac B Newer Title");
    expect(mergedSess.meta.sourceDevice).toBe("mac-b");
    expect(mergedSess.meta.codeCommitSha).toBe("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    expect(mergedSess.meta.codeBranch).toBe("feat/b");
    expect(mergedSess.meta.createdAt).toBe("2026-12-01T09:30:00.000Z");
    expect(mergedSess.meta.updatedAt).toBe("2026-12-01T12:00:00.000Z");

    // Verify MergeRecord JSON is valid and readable through repo.getSession()
    expect(mergedSess.merges).toHaveLength(1);
    const rec = mergedSess.merges[0]!;
    expect(rec.strategy).toBe("structural");
    expect(rec.baseCommit).toBe(baseCommitRes.sha!);
    expect(rec.oursBranch).toBe("main");
    expect(rec.theirsBranch).toBe("device-b");
    expect(rec.conflictsResolved.length).toBeGreaterThanOrEqual(1);
    const rawRecAbs = toRepoAbsPath(repo.paths, res.mergeRecordsWritten[0]!);
    expect(MergeRecordSchema.parse(JSON.parse(readFileSync(rawRecAbs, "utf-8"))).id).toBe(rec.id);

    assertNoConflictMarkersInRepo(repo.paths.repoDir);
  });

  test("resolves context.md conflicts cleanly (empty vs non-empty and both changed with merged-from note)", async () => {
    const home = createTempDir("huma-merge-context-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a" });

    const sess1 = await repo.createSession({
      projectFingerprint: "_global",
      title: "Context Both Changed",
      slug: "ctx-both",
      initialContext: "# Base Context\nInitial notes.\n",
    });
    const sess2 = await repo.createSession({
      projectFingerprint: "_global",
      title: "Context One Empty",
      slug: "ctx-empty",
      initialContext: "# Initial\n",
    });
    await repo.commit({ all: true, message: "Base contexts" });

    await repo.createBranch("other", { checkout: false });

    // Ours (older for ctx-both, empty for ctx-empty)
    const ctx1Abs = toRepoAbsPath(repo.paths, getSessionContextRelPath("_global", sess1.slug));
    const meta1Abs = toRepoAbsPath(repo.paths, getSessionMetaRelPath("_global", sess1.slug));
    const ctx2Abs = toRepoAbsPath(repo.paths, getSessionContextRelPath("_global", sess2.slug));

    writeFileSync(ctx1Abs, "# Context From Ours\nOlder details.\n", "utf-8");
    const meta1Ours = parseYamlWithSchema(readFileSync(meta1Abs, "utf-8"), SessionMetaSchema);
    writeFileSync(
      meta1Abs,
      stringifyYaml({ ...meta1Ours, updatedAt: "2026-12-01T10:00:00.000Z" }),
      "utf-8",
    );
    writeFileSync(ctx2Abs, "   \n", "utf-8");
    await repo.commit({ all: true, message: "Ours context updates" });

    // Theirs (newer for ctx-both, non-empty for ctx-empty)
    await repo.switchBranch("other");
    writeFileSync(ctx1Abs, "# Context From Theirs\nNewer details.\n", "utf-8");
    const meta1Theirs = parseYamlWithSchema(readFileSync(meta1Abs, "utf-8"), SessionMetaSchema);
    writeFileSync(
      meta1Abs,
      stringifyYaml({ ...meta1Theirs, updatedAt: "2026-12-01T14:00:00.000Z" }),
      "utf-8",
    );
    writeFileSync(ctx2Abs, "# Preserved Non-Empty Context\nValuable summary.\n", "utf-8");
    await repo.commit({ all: true, message: "Theirs context updates" });

    await repo.switchBranch("main");
    const res = await reconcileBranches(repo, "other");
    expect(res.status).toBe("merged");

    const merged1 = repo.getSession("_global", sess1.slug)!;
    expect(merged1.context).toContain("# Context From Theirs");
    expect(merged1.context).toContain("<!-- merged-from: main");
    expect(merged1.context).not.toContain("<<<<<<<");

    const merged2 = repo.getSession("_global", sess2.slug)!;
    expect(merged2.context).toContain("# Preserved Non-Empty Context");
    expect(merged2.context).not.toContain("<<<<<<<");

    assertNoConflictMarkersInRepo(repo.paths.repoDir);
  });

  test("enforces RC-4 inline vs .huma-blob.json exclusivity across threshold crossing conflicts (zero duplicate files)", async () => {
    const home = createTempDir("huma-merge-rc4-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });

    // Session 1: base has inline db -> ours modifies inline (older), theirs grows >128B to blob pointer (newer)
    const s1 = await repo.createSession({
      projectFingerprint: "_global",
      title: "Inline To Blob Crossing",
      slug: "cross-to-blob",
    });
    await repo.writeArtifact("_global", s1.slug, ".huma-native/antigravity/conversation.db", "base-small-db");

    // Session 2: base has inline db -> ours modifies inline (NEWER), theirs grows >128B to blob pointer (older)
    const s2 = await repo.createSession({
      projectFingerprint: "_global",
      title: "Inline Newer Beats Older Blob",
      slug: "inline-newer-wins",
    });
    await repo.writeArtifact("_global", s2.slug, "snapshot.bin", "base-inline-snap");

    // Session 3: base has NEITHER -> ours adds inline (older), theirs adds blob pointer (newer) [non-conflicting Add/Add!]
    const s3 = await repo.createSession({
      projectFingerprint: "_global",
      title: "Add-Add Threshold Crossing",
      slug: "add-add-crossing",
    });

    await repo.commit({ all: true, message: "Base artifacts" });
    await repo.createBranch("other", { checkout: false });

    const setUpdatedAt = (slug: string, iso: string) => {
      const abs = toRepoAbsPath(repo.paths, getSessionMetaRelPath("_global", slug));
      const meta = parseYamlWithSchema(readFileSync(abs, "utf-8"), SessionMetaSchema);
      writeFileSync(abs, stringifyYaml({ ...meta, updatedAt: iso }), "utf-8");
    };

    // Ours edits
    await repo.writeArtifact("_global", s1.slug, ".huma-native/antigravity/conversation.db", "ours-inline-v2");
    setUpdatedAt(s1.slug, "2026-12-01T10:00:00.000Z");

    await repo.writeArtifact("_global", s2.slug, "snapshot.bin", "ours-inline-newest");
    setUpdatedAt(s2.slug, "2026-12-01T15:00:00.000Z"); // NEWER!

    await repo.writeArtifact("_global", s3.slug, "new.db", "small-inline-from-ours");
    setUpdatedAt(s3.slug, "2026-12-01T10:00:00.000Z");

    await repo.commit({ all: true, message: "Ours artifact updates" });

    // Theirs edits
    await repo.switchBranch("other");
    const bigDb1 = new Uint8Array(300).fill(0x41);
    const bigSnap2 = new Uint8Array(300).fill(0x42);
    const bigDb3 = new Uint8Array(300).fill(0x43);

    const w1 = await repo.writeArtifact(
      "_global",
      s1.slug,
      ".huma-native/antigravity/conversation.db",
      bigDb1,
    );
    expect(w1.storedAsBlobPointer).toBe(true);
    setUpdatedAt(s1.slug, "2026-12-01T14:00:00.000Z"); // NEWER!

    const w2 = await repo.writeArtifact("_global", s2.slug, "snapshot.bin", bigSnap2);
    expect(w2.storedAsBlobPointer).toBe(true);
    setUpdatedAt(s2.slug, "2026-12-01T11:00:00.000Z"); // OLDER!

    const w3 = await repo.writeArtifact("_global", s3.slug, "new.db", bigDb3);
    expect(w3.storedAsBlobPointer).toBe(true);
    setUpdatedAt(s3.slug, "2026-12-01T14:00:00.000Z"); // NEWER!

    await repo.commit({ all: true, message: "Theirs artifact updates" });

    await repo.switchBranch("main");
    const res = await reconcileBranches(repo, "other");
    expect(res.status).toBe("merged");

    // Verify s1: ONLY .huma-blob.json exists, NO inline file!
    const s1Direct = toRepoAbsPath(
      repo.paths,
      posix.join(getSessionArtifactsRelDir("_global", s1.slug), ".huma-native/antigravity/conversation.db"),
    );
    const s1Pointer = `${s1Direct}.huma-blob.json`;
    expect(existsSync(s1Direct)).toBe(false);
    expect(existsSync(s1Pointer)).toBe(true);
    expect(repo.readArtifact("_global", s1.slug, ".huma-native/antigravity/conversation.db")?.content).toEqual(
      bigDb1,
    );

    // Verify s2: ONLY inline file exists, NO .huma-blob.json!
    const s2Direct = toRepoAbsPath(
      repo.paths,
      posix.join(getSessionArtifactsRelDir("_global", s2.slug), "snapshot.bin"),
    );
    const s2Pointer = `${s2Direct}.huma-blob.json`;
    expect(existsSync(s2Direct)).toBe(true);
    expect(existsSync(s2Pointer)).toBe(false);
    expect(
      new TextDecoder().decode(repo.readArtifact("_global", s2.slug, "snapshot.bin")!.content),
    ).toBe("ours-inline-newest");

    // Verify s3 (non-conflicting Add/Add sweep): ONLY .huma-blob.json exists, NO inline file!
    const s3Direct = toRepoAbsPath(
      repo.paths,
      posix.join(getSessionArtifactsRelDir("_global", s3.slug), "new.db"),
    );
    const s3Pointer = `${s3Direct}.huma-blob.json`;
    expect(existsSync(s3Direct)).toBe(false);
    expect(existsSync(s3Pointer)).toBe(true);
    expect(repo.readArtifact("_global", s3.slug, "new.db")?.content).toEqual(bigDb3);

    assertNoConflictMarkersInRepo(repo.paths.repoDir);
  });

  test("resolves huma.json, exact turn filename collision, and unknown binary file deterministically", async () => {
    const home = createTempDir("huma-merge-misc-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 512 * 1024 });

    const sess = await repo.createSession({
      projectFingerprint: "_global",
      title: "Collision Test",
      slug: "collision-test",
    });
    const turnRel = posix.join(getSessionTurnsRelDir("_global", sess.slug), "0001_mac-a_aabbcc.json");
    const turnAbs = toRepoAbsPath(repo.paths, turnRel);
    const baseTurn = {
      schemaVersion: 1,
      id: "aabbccddeeff0011",
      sequence: 1,
      stepIndex: 0,
      role: "user",
      type: "message",
      sourceHarness: "manual",
      sourceDevice: "mac-a",
      createdAt: "2026-12-01T10:00:00.000Z",
      model: null,
      status: "completed",
      content: "Base turn",
      thinking: null,
      parentTurnId: null,
    };
    writeFileSync(turnAbs, `${JSON.stringify(baseTurn, null, 2)}\n`, "utf-8");
    writeFileSync(join(repo.paths.repoDir, "custom.bin"), new Uint8Array([0, 1, 2, 3]));
    await repo.commit({ all: true, message: "Base misc files" });

    await repo.createBranch("other", { checkout: false });

    // Ours changes (older commit timestamp)
    writeFileSync(
      repo.paths.repoConfigPath,
      `${JSON.stringify(
        RepoConfigSchema.parse({
          schemaVersion: 1,
          blobThresholdBytes: 262144,
          createdAt: "2026-12-01T10:00:00.000Z",
        }),
        null,
        2,
      )}\n`,
      "utf-8",
    );
    writeFileSync(
      turnAbs,
      `${JSON.stringify({ ...baseTurn, content: "Ours turn content" }, null, 2)}\n`,
      "utf-8",
    );
    writeFileSync(join(repo.paths.repoDir, "custom.bin"), new Uint8Array([0x10, 0x20, 0x30]));
    await repo.git.stageAll();
    await repo.git.exec(["commit", "-m", "Ours misc edits"], {
      env: {
        GIT_AUTHOR_DATE: "2026-12-01T10:00:00Z",
        GIT_COMMITTER_DATE: "2026-12-01T10:00:00Z",
      },
    });

    // Theirs changes (newer commit timestamp)
    await repo.switchBranch("other");
    writeFileSync(
      repo.paths.repoConfigPath,
      `${JSON.stringify(
        RepoConfigSchema.parse({
          schemaVersion: 1,
          blobThresholdBytes: 2097152,
          createdAt: "2026-12-01T08:00:00.000Z", // earlier createdAt!
        }),
        null,
        2,
      )}\n`,
      "utf-8",
    );
    writeFileSync(
      turnAbs,
      `${JSON.stringify({ ...baseTurn, content: "Theirs turn content" }, null, 2)}\n`,
      "utf-8",
    );
    writeFileSync(join(repo.paths.repoDir, "custom.bin"), new Uint8Array([0xaa, 0xbb, 0xcc, 0xdd]));
    await repo.git.stageAll();
    await repo.git.exec(["commit", "-m", "Theirs misc edits"], {
      env: {
        GIT_AUTHOR_DATE: "2026-12-01T15:00:00Z",
        GIT_COMMITTER_DATE: "2026-12-01T15:00:00Z",
      },
    });

    await repo.switchBranch("main");
    const res = await reconcileBranches(repo, "other");
    expect(res.status).toBe("merged");

    // huma.json: earliest createdAt + ours blobThresholdBytes
    const mergedCfg = repo.loadRepoConfig();
    expect(mergedCfg.schemaVersion).toBe(1);
    expect(mergedCfg.createdAt).toBe("2026-12-01T08:00:00.000Z");
    expect(mergedCfg.blobThresholdBytes).toBe(262144);

    // Exact same turn filename collision: keeps ours cleanly
    const mergedSess = repo.getSession("_global", sess.slug)!;
    expect(mergedSess.turns[0]!.content).toBe("Ours turn content");

    // Unknown binary file: keeps newer commit side (theirs)
    expect(new Uint8Array(readFileSync(join(repo.paths.repoDir, "custom.bin")))).toEqual(
      new Uint8Array([0xaa, 0xbb, 0xcc, 0xdd]),
    );

    assertNoConflictMarkersInRepo(repo.paths.repoDir);
  });

  test("aborts cleanly without losing work on dirty working tree, and supports dryRun preview", async () => {
    const home = createTempDir("huma-merge-safety-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a" });

    const sess = await repo.createSession({
      projectFingerprint: "_global",
      title: "Safety Test",
      slug: "safety-test",
    });
    await repo.commit({ all: true, message: "Base" });
    await repo.createBranch("other", { checkout: false });

    // Diverge both branches on context.md
    await repo.updateContext("_global", sess.slug, "# Ours Context\n");
    const oursCommit = (await repo.commit({ all: true, message: "Ours" })).sha!;

    await repo.switchBranch("other");
    await repo.updateContext("_global", sess.slug, "# Theirs Context\n");
    await repo.commit({ all: true, message: "Theirs" });

    await repo.switchBranch("main");

    // 1. dryRun previews conflicts without modifying HEAD or working tree
    const dry = await reconcileBranches(repo, "other", { dryRun: true });
    expect(dry.status).toBe("dry_run");
    expect(dry.dryRun).toBe(true);
    expect(dry.merged).toBe(false);
    expect(dry.conflictsResolved).toBeGreaterThanOrEqual(1);
    expect(await repo.git.getHeadCommit()).toBe(oursCommit);
    expect(await repo.git.isMergeInProgress()).toBe(false);
    expect((await repo.git.status()).isClean).toBe(true);
    expect(existsSync(toRepoAbsPath(repo.paths, getSessionMergesRelDir("_global", sess.slug)))).toBe(
      true,
    );
    expect(repo.getSession("_global", sess.slug)?.merges).toHaveLength(0);

    // 2. Dirty working tree safely returns skippedDirty without touching uncommitted work
    const uncommittedNote = "# Uncommitted local draft — MUST NOT BE LOST\n";
    await repo.updateContext("_global", sess.slug, uncommittedNote);
    const dirtyRes = await reconcileBranches(repo, "other");
    expect(dirtyRes.status).toBe("skipped_dirty");
    expect(dirtyRes.skippedDirty).toBe(true);
    expect(dirtyRes.merged).toBe(false);
    expect(await repo.git.getHeadCommit()).toBe(oursCommit);
    expect(await repo.git.isMergeInProgress()).toBe(false);
    expect(repo.getSession("_global", sess.slug)?.context).toBe(uncommittedNote);
  });

  test("dryRun on a clean disjoint merge aborts completely without leaving theirs files in working tree", async () => {
    const home = createTempDir("huma-merge-dryrun-clean-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a" });

    // Seed _global with "manual" harness on base commit so project.yaml is untouched on both branches
    await repo.createSession({
      projectFingerprint: "_global",
      title: "Seed Session",
      slug: "seed-session",
      sourceHarness: "manual",
    });
    await repo.commit({ all: true, message: "Seed _global harness" });
    await repo.createBranch("other", { checkout: false });

    await repo.createSession({
      projectFingerprint: "_global",
      title: "Main Session",
      slug: "main-only",
      sourceHarness: "manual",
    });
    const oursCommit = (await repo.commit({ all: true, message: "Main session" })).sha!;

    await repo.switchBranch("other");
    await repo.createSession({
      projectFingerprint: "_global",
      title: "Other Session",
      slug: "other-only",
      sourceHarness: "manual",
    });
    await repo.commit({ all: true, message: "Other session" });

    await repo.switchBranch("main");
    const dry = await reconcileBranches(repo, "other", { dryRun: true });
    expect(dry.status).toBe("dry_run");
    expect(dry.merged).toBe(false);
    expect(dry.conflictsDetected).toBe(0);
    expect(dry.conflictsResolved).toBe(0);
    expect(dry.sessionsTouched).toContain("_global/other-only");
    expect(await repo.git.getHeadCommit()).toBe(oursCommit);
    expect(await repo.git.isMergeInProgress()).toBe(false);
    expect((await repo.git.status()).isClean).toBe(true);
    expect(repo.getSession("_global", "other-only")).toBeNull();
  });

  test("rolls back cleanly (including HEAD-tracked RC-4 deleted files and untracked MergeRecords) if an error occurs mid-merge", async () => {
    const home = createTempDir("huma-merge-rollback-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });

    const sess = await repo.createSession({
      projectFingerprint: "_global",
      title: "Rollback RC-4 Test",
      slug: "rollback-rc4",
    });
    await repo.commit({ all: true, message: "Base" });
    await repo.createBranch("other", { checkout: false });

    const setUpdatedAt = (iso: string) => {
      const abs = toRepoAbsPath(repo.paths, getSessionMetaRelPath("_global", sess.slug));
      const meta = parseYamlWithSchema(readFileSync(abs, "utf-8"), SessionMetaSchema);
      writeFileSync(abs, stringifyYaml({ ...meta, updatedAt: iso }), "utf-8");
    };

    // Ours adds inline new.db (older) -> HEAD-tracked file that RC-4 sweep deletes before stageAll()
    await repo.writeArtifact("_global", sess.slug, "new.db", "ours-inline-must-survive");
    setUpdatedAt("2026-12-01T10:00:00.000Z");
    const oursCommit = (await repo.commit({ all: true, message: "Ours inline new.db" })).sha!;

    // Theirs adds blob pointer new.db.huma-blob.json (newer)
    await repo.switchBranch("other");
    const bigDb = new Uint8Array(300).fill(0x5a);
    const wrote = await repo.writeArtifact("_global", sess.slug, "new.db", bigDb);
    expect(wrote.storedAsBlobPointer).toBe(true);
    setUpdatedAt("2026-12-01T14:00:00.000Z");
    await repo.commit({ all: true, message: "Theirs blob new.db" });

    await repo.switchBranch("main");

    // Simulate a failure inside stageAll() AFTER RC-4 sweep deleted ours's HEAD-tracked new.db and MergeRecord JSON was written
    const origStageAll = repo.git.stageAll.bind(repo.git);
    repo.git.stageAll = async () => {
      throw new Error("Simulated stageAll failure mid-merge");
    };

    try {
      await expect(reconcileBranches(repo, "other")).rejects.toThrow(
        "Simulated stageAll failure mid-merge",
      );
    } finally {
      repo.git.stageAll = origStageAll;
    }

    // Repository MUST be 100% clean, not mid-merge, at oursCommit, with ours's new.db intact and zero leftover MergeRecords
    expect(await repo.git.isMergeInProgress()).toBe(false);
    expect(await repo.git.getHeadCommit()).toBe(oursCommit);
    expect((await repo.git.status()).isClean).toBe(true);
    const directAbs = toRepoAbsPath(
      repo.paths,
      posix.join(getSessionArtifactsRelDir("_global", sess.slug), "new.db"),
    );
    expect(existsSync(directAbs)).toBe(true);
    expect(existsSync(`${directAbs}.huma-blob.json`)).toBe(false);
    expect(readFileSync(directAbs, "utf-8")).toBe("ours-inline-must-survive");
    expect(repo.getSession("_global", sess.slug)?.merges).toHaveLength(0);
  });

  test("rejects detached HEAD when explicit oursBranch option is required", async () => {
    const home = createTempDir("huma-merge-detached-");
    const repo = new HumaRepository({ humaHome: home });
    await repo.init({ deviceId: "mac-a" });
    await repo.createBranch("other", { checkout: false });
    await repo.createSession({
      projectFingerprint: "_global",
      title: "Detached Test",
      slug: "detached-test",
    });
    const headSha = (await repo.commit({ all: true, message: "Main commit" })).sha!;
    await repo.git.exec(["checkout", "--detach", headSha]);

    await expect(reconcileBranches(repo, "other", { oursBranch: "main" })).rejects.toThrow(
      /detached HEAD/,
    );
  });
});
