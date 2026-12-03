import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  GLOBAL_PROJECT_FINGERPRINT,
  HumaNotInitializedError,
  HumaRepository,
} from "../src/index.ts";

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function createFakeCodeRepo(): Promise<string> {
  const dir = createTempDir("huma-code-repo-");
  const run = async (args: string[]) => {
    const proc = Bun.spawn(["git", "-C", dir, ...args], { stdout: "pipe", stderr: "pipe" });
    const code = await proc.exited;
    if (code !== 0) {
      throw new Error(await new Response(proc.stderr).text());
    }
  };
  await run(["init", "-b", "main"]);
  await run(["config", "user.name", "Dev"]);
  await run(["config", "user.email", "dev@example.com"]);
  writeFileSync(join(dir, "index.ts"), "export const answer = 42;\n");
  await run(["add", "."]);
  await run(["commit", "-m", "init code repo"]);
  await run(["remote", "add", "origin", "git@github.com:acme/cool-project.git"]);
  return dir;
}

async function getGitPorcelain(dir: string): Promise<string> {
  const proc = Bun.spawn(["git", "-C", dir, "status", "--porcelain"], { stdout: "pipe" });
  await proc.exited;
  return (await new Response(proc.stdout).text()).trim();
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("HumaRepository core lifecycle", () => {
  test("throws HumaNotInitializedError before init", async () => {
    const humaHome = createTempDir("huma-home-uninit-");
    const repo = new HumaRepository({ humaHome });
    expect(repo.isInitialized()).toBe(false);
    await expect(repo.status()).rejects.toBeInstanceOf(HumaNotInitializedError);
  });

  test("initializes ~/.huma/ cleanly, is idempotent, and never pollutes business repo", async () => {
    const humaHome = createTempDir("huma-home-");
    const codeRepo = await createFakeCodeRepo();
    const repo = new HumaRepository({ humaHome });

    const init1 = await repo.init({
      deviceId: "mac-a",
      deviceName: "MacBook-A",
      blobThresholdBytes: 128,
      detectedHarnesses: {
        antigravity: { detected: true, enabled: true, dataDir: "/fake/.gemini/antigravity" },
      },
    });
    expect(init1.alreadyInitialized).toBe(false);
    expect(init1.headCommit).toBeTruthy();
    expect(existsSync(repo.paths.configPath)).toBe(true);
    expect(existsSync(repo.paths.devicePathsPath)).toBe(true);
    expect(existsSync(repo.paths.repoConfigPath)).toBe(true);

    // Re-init should preserve deviceId and update harnesses safely
    const init2 = await repo.init({
      deviceId: "should-not-overwrite",
      detectedHarnesses: {
        "claude-code": { detected: true, enabled: true, dataDir: "/fake/.claude" },
      },
    });
    expect(init2.alreadyInitialized).toBe(true);
    expect(init2.config.deviceId).toBe("mac-a");
    expect(init2.config.harnesses.antigravity?.detected).toBe(true);
    expect(init2.config.harnesses["claude-code"]?.detected).toBe(true);

    // Create session, turns, inline + blob artifacts, commit, and verify business repo untouched
    const session = await repo.createSession({
      cwd: codeRepo,
      title: "Implement Auth Flow",
      sourceHarness: "antigravity",
      tags: ["auth", "phase1"],
    });
    expect(session.slug).toBe("implement-auth-flow");
    expect(session.codeBranch).toBe("main");
    expect(session.codeCommitSha).toBeTruthy();

    const projects = repo.listProjects();
    const codeProject = projects.find((p) => p.meta.fingerprint !== GLOBAL_PROJECT_FINGERPRINT)!;
    expect(codeProject.meta.name).toBe("cool-project");
    expect(codeProject.meta.harnesses).toContain("antigravity");
    expect(codeProject.localPaths).toHaveLength(1);

    const turn1 = await repo.appendTurn(codeProject.meta.fingerprint, session.slug, {
      role: "user",
      content: "Let's design JWT token refresh.",
      model: "gemini-2.5-pro",
    });
    const turn2 = await repo.appendTurn(codeProject.meta.fingerprint, session.slug, {
      role: "assistant",
      sourceDevice: "mac-b",
      content: "We should rotate refresh tokens on every use.",
      thinking: "Consider replay attack detection.",
      model: "gemini-2.5-pro",
      usage: { inputTokens: 80, outputTokens: 150, totalTokens: 230 },
    });

    expect(turn1.filename).toMatch(/^0001_mac-a_[a-f0-9]{6}\.json$/);
    expect(turn2.filename).toMatch(/^0002_mac-b_[a-f0-9]{6}\.json$/);
    expect(turn2.turn.parentTurnId).toBe(turn1.turn.id);

    // Small artifact stored inline
    const smallArt = await repo.writeArtifact(
      codeProject.meta.fingerprint,
      session.slug,
      "plan.md",
      "# Auth Plan\nStep 1: Issue JWT\n",
    );
    expect(smallArt.storedAsBlobPointer).toBe(false);

    // Large artifact (> 128 bytes threshold configured above) stored as blob pointer + cache
    const largePayload = new TextEncoder().encode("X".repeat(512));
    const largeArt = await repo.writeArtifact(
      codeProject.meta.fingerprint,
      session.slug,
      "diagrams/architecture.png",
      largePayload,
      { mimeType: "image/png" },
    );
    expect(largeArt.storedAsBlobPointer).toBe(true);
    expect(largeArt.pointer?.sizeBytes).toBe(512);

    const readBack = repo.readArtifact(
      codeProject.meta.fingerprint,
      session.slug,
      "diagrams/architecture.png",
    );
    expect(readBack?.isBlobPointer).toBe(true);
    expect(readBack?.content.byteLength).toBe(512);

    // Path traversal must be rejected
    await expect(
      repo.writeArtifact(codeProject.meta.fingerprint, session.slug, "../../evil.txt", "nope"),
    ).rejects.toThrow(/Invalid artifact relative path/);

    // Check status before commit
    const dirtyStatus = await repo.status({ cwd: codeRepo });
    expect(dirtyStatus.isClean).toBe(false);
    expect(dirtyStatus.pending.byProject[codeProject.meta.fingerprint]?.turns).toBe(2);
    expect(dirtyStatus.pending.byProject[codeProject.meta.fingerprint]?.artifacts).toBe(2);

    // Commit
    const commitRes = await repo.commit({
      cwd: codeRepo,
      message: "Capture auth planning session",
    });
    expect(commitRes.committed).toBe(true);
    expect(commitRes.filesCommitted).toBeGreaterThanOrEqual(5);

    const cleanStatus = await repo.status({ cwd: codeRepo });
    expect(cleanStatus.isClean).toBe(true);

    // Nothing-to-commit returns cleanly
    const noopCommit = await repo.commit({ cwd: codeRepo });
    expect(noopCommit.committed).toBe(false);
    expect(noopCommit.reason).toBe("nothing_to_commit");

    // Verify business code repository was NEVER polluted
    expect(await getGitPorcelain(codeRepo)).toBe("");
  });

  test("supports checkpoint, branch creation/switching, log, and semantic IR diff", async () => {
    const humaHome = createTempDir("huma-home-branch-");
    const codeRepo = await createFakeCodeRepo();
    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-main" });

    const session = await repo.createSession({
      cwd: codeRepo,
      title: "Storage Backend Design",
      slug: "storage-design",
      sourceHarness: "antigravity",
    });

    const fp = (await repo.status({ cwd: codeRepo })).currentProject!.fingerprint;
    await repo.appendTurn(fp, session.slug, {
      role: "user",
      content: "Should we use Git bundles over rclone?",
    });
    await repo.commit({ cwd: codeRepo, message: "Initial storage discussion" });

    // Create a named checkpoint milestone
    const cp = await repo.checkpoint({
      name: "v1-design",
      message: "Baseline storage architecture",
      cwd: codeRepo,
      sessionSlug: session.slug,
    });
    expect(cp.checkpointName).toBe("v1-design");
    expect(cp.tagName).toBe("checkpoint/v1-design");

    // Branch off the checkpoint using shorthand name
    const expBranch = await repo.createBranch("exp/r2-direct", {
      fromRef: "v1-design",
      checkout: true,
    });
    expect(expBranch.isCurrent).toBe(true);
    expect(expBranch.name).toBe("exp/r2-direct");

    // Add branch-specific turn, artifact, and context update
    await repo.appendTurn(fp, session.slug, {
      role: "assistant",
      model: "claude-sonnet-4",
      content: "We can push git bundles + blob objects directly to Cloudflare R2 via rclone.",
    });
    await repo.writeArtifact(fp, session.slug, "r2-notes.md", "# R2 Notes\nUse ETag optimistic locking.\n");
    await repo.updateContext(fp, session.slug, "# Storage Design\n\nDecided: R2 via rclone bundles.\n");
    await repo.commit({ cwd: codeRepo, message: "Explore R2 direct transport" });

    // Switch back to main and add a different turn to create true divergence
    await repo.switchBranch("main");
    await repo.appendTurn(fp, session.slug, {
      role: "assistant",
      model: "gemini-2.5-pro",
      content: "Let's also support native GitHub SSH remotes alongside rclone.",
    });
    await repo.commit({ cwd: codeRepo, message: "Add native GitHub SSH requirement" });

    // Inspect branches
    const branches = await repo.listBranches();
    expect(branches.map((b) => b.name).sort()).toEqual(["exp/r2-direct", "main"]);

    // Inspect log across all branches
    const logAll = await repo.log({ all: true, projectFingerprint: fp });
    expect(logAll.length).toBeGreaterThanOrEqual(4);
    const cpLogEntry = logAll.find((e) => e.checkpoints.includes("v1-design"));
    expect(cpLogEntry).toBeDefined();
    expect(cpLogEntry?.trailers["Huma-Checkpoint"]).toBe("v1-design");

    // Semantic IR diff between main and exp/r2-direct
    const diff = await repo.diff({ refA: "main", refB: "exp/r2-direct" });
    expect(diff.hasChanges).toBe(true);
    expect(diff.mergeBase).toBe(cp.sha);
    expect(diff.projects).toHaveLength(1);

    const sessDiff = diff.projects[0]!.sessions[0]!;
    expect(sessDiff.sessionSlug).toBe("storage-design");
    expect(sessDiff.contextChanged).toBe(true);
    expect(sessDiff.artifacts.some((a) => a.artifactName === "r2-notes.md" && a.kind === "added")).toBe(
      true,
    );
    // One turn deleted (main's divergent turn) and one added (exp's turn)
    expect(sessDiff.turns.some((t) => t.kind === "added" && t.contentPreview.includes("Cloudflare R2"))).toBe(
      true,
    );
    expect(sessDiff.turns.some((t) => t.kind === "deleted" && t.contentPreview.includes("GitHub SSH"))).toBe(
      true,
    );

    // Diff working tree (untracked turn before commit)
    await repo.appendTurn(fp, session.slug, {
      role: "user",
      content: "Uncommitted follow-up question",
    });
    const wtDiff = await repo.diff();
    expect(wtDiff.hasChanges).toBe(true);
    expect(
      wtDiff.projects[0]!.sessions[0]!.turns.some(
        (t) => t.kind === "added" && t.contentPreview.includes("Uncommitted follow-up"),
      ),
    ).toBe(true);

    // Delete feature branch (force since unmerged)
    await repo.deleteBranch("exp/r2-direct", true);
    const remaining = await repo.listBranches();
    expect(remaining.map((b) => b.name)).toEqual(["main"]);
  });

  test("handles commit --note shorthand cleanly", async () => {
    const humaHome = createTempDir("huma-home-note-");
    const workDir = createTempDir("huma-note-project-");
    mkdirSync(workDir, { recursive: true });

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-note" });

    const res = await repo.commit({
      cwd: workDir,
      note: "Decided on Bun workspace monorepo structure",
      message: "Record architecture decision",
    });

    expect(res.committed).toBe(true);
    expect(res.sessionSlug).toBe("notes");

    const sessions = repo.listSessions({ projectFingerprint: res.projectFingerprint! });
    expect(sessions).toHaveLength(1);
    expect(sessions[0]!.turnCount).toBe(1);
  });

  test("RC-4: deletes stale inline/pointer opposite file across blob threshold transitions and prefers blob pointer on legacy duplicate commits", async () => {
    const humaHome = createTempDir("huma-home-blob-dedup-");
    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-dedup", blobThresholdBytes: 128 });

    const sess = await repo.createSession({
      projectFingerprint: GLOBAL_PROJECT_FINGERPRINT,
      title: "Blob Threshold Transition",
      sourceHarness: "antigravity",
      sourceConversationId: "conv-dedup-1",
    });

    const relName = ".huma-native/antigravity/conversation.db";
    const smallBytes = new Uint8Array(64).fill(0x11);
    const largeBytes = new Uint8Array(256).fill(0x22);
    const shrunkBytes = new Uint8Array(48).fill(0x33);

    // 1. Write small inline artifact
    const r1 = await repo.writeArtifact(GLOBAL_PROJECT_FINGERPRINT, sess.slug, relName, smallBytes);
    expect(r1.storedAsBlobPointer).toBe(false);
    const inlineAbs = join(
      repo.paths.repoDir,
      "projects",
      GLOBAL_PROJECT_FINGERPRINT,
      "sessions",
      sess.slug,
      "artifacts",
      relName,
    );
    const pointerAbs = `${inlineAbs}.huma-blob.json`;
    expect(existsSync(inlineAbs)).toBe(true);
    expect(existsSync(pointerAbs)).toBe(false);

    // 2. Grow past 128 B threshold -> writes .huma-blob.json AND deletes old inline file!
    const r2 = await repo.writeArtifact(GLOBAL_PROJECT_FINGERPRINT, sess.slug, relName, largeBytes);
    expect(r2.storedAsBlobPointer).toBe(true);
    expect(existsSync(inlineAbs)).toBe(false);
    expect(existsSync(pointerAbs)).toBe(true);
    expect(repo.readArtifact(GLOBAL_PROJECT_FINGERPRINT, sess.slug, relName)!.content).toEqual(
      largeBytes,
    );

    // 3. Shrink back below threshold -> writes inline AND deletes old .huma-blob.json!
    const r3 = await repo.writeArtifact(GLOBAL_PROJECT_FINGERPRINT, sess.slug, relName, shrunkBytes);
    expect(r3.storedAsBlobPointer).toBe(false);
    expect(existsSync(inlineAbs)).toBe(true);
    expect(existsSync(pointerAbs)).toBe(false);

    // 4. Simulate legacy commit where BOTH stale inline and newer .huma-blob.json coexist in Git
    const r4 = await repo.writeArtifact(GLOBAL_PROJECT_FINGERPRINT, sess.slug, relName, largeBytes);
    expect(r4.storedAsBlobPointer).toBe(true);
    writeFileSync(inlineAbs, smallBytes); // Re-inject stale inline file alongside pointer
    await repo.commit({ all: true, message: "Legacy duplicate inline + pointer commit" });

    // readArtifact and getSessionAtRef MUST deduplicate and return the newer blob pointer (largeBytes)!
    expect(repo.readArtifact(GLOBAL_PROJECT_FINGERPRINT, sess.slug, relName)!.content).toEqual(
      largeBytes,
    );
    const snap = await repo.getSessionAtRef("HEAD", GLOBAL_PROJECT_FINGERPRINT, sess.slug);
    const matching = snap!.artifacts.filter((a) => a.relativeName === relName);
    expect(matching).toHaveLength(1);
    expect(matching[0]!.isBlobPointer).toBe(true);
    expect(matching[0]!.content).toEqual(largeBytes);

    // Re-importing the same largeBytes cleans up the legacy duplicate inline file automatically!
    const reimport = await repo.importSession({
      projectFingerprint: GLOBAL_PROJECT_FINGERPRINT,
      title: "Blob Threshold Transition",
      sourceHarness: "antigravity",
      sourceConversationId: "conv-dedup-1",
      turns: [],
      artifacts: [{ relativeName: relName, content: largeBytes }],
    });
    expect(reimport.artifactsWritten).toBe(1);
    expect(existsSync(inlineAbs)).toBe(false);
    expect(existsSync(pointerAbs)).toBe(true);
  });

  test("loadConfig and saveConfig preserve shared config.update preferences and passthrough keys", async () => {
    const humaHome = createTempDir("huma-home-update-config-");
    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-update-prefs" });

    // Simulate Huma.app / CLI writing shared config.update fields into ~/.huma/config.json
    const raw = JSON.parse(readFileSync(repo.paths.configPath, "utf-8")) as Record<string, unknown>;
    raw.update = {
      mirror: "https://mirror.example.com/gh",
      proxy: "http://127.0.0.1:7890",
      autoCheck: true,
      checkIntervalHours: 6,
      autoDownload: true,
      snoozedUntil: "2026-12-05T00:00:00Z",
      skippedVersion: "0.2.7",
      futureCustomFlag: "keep-me",
    };
    writeFileSync(repo.paths.configPath, `${JSON.stringify(raw, null, 2)}\n`, "utf-8");

    // Round-trip through loadConfig() + saveConfig() (e.g. huma lang / huma remote add / huma init)
    const loaded = repo.loadConfig();
    expect(loaded.update).toEqual({
      mirror: "https://mirror.example.com/gh",
      proxy: "http://127.0.0.1:7890",
      autoCheck: true,
      checkIntervalHours: 6,
      autoDownload: true,
      snoozedUntil: "2026-12-05T00:00:00Z",
      skippedVersion: "0.2.7",
      futureCustomFlag: "keep-me",
    });

    loaded.language = "zh-CN";
    repo.saveConfig(loaded);

    const diskAfterSave = JSON.parse(readFileSync(repo.paths.configPath, "utf-8")) as {
      language?: string;
      update?: Record<string, unknown>;
    };
    expect(diskAfterSave.language).toBe("zh-CN");
    expect(diskAfterSave.update).toEqual({
      mirror: "https://mirror.example.com/gh",
      proxy: "http://127.0.0.1:7890",
      autoCheck: true,
      checkIntervalHours: 6,
      autoDownload: true,
      snoozedUntil: "2026-12-05T00:00:00Z",
      skippedVersion: "0.2.7",
      futureCustomFlag: "keep-me",
    });
  });

  test("re-running init preserves existing enabled: false harness flags without clobbering them to true", async () => {
    const humaHome = createTempDir("huma-home-reinit-enabled-");
    const repo = new HumaRepository({ humaHome });

    await repo.init({
      deviceId: "mac-harness-optin",
      detectedHarnesses: {
        antigravity: { detected: true, enabled: true, dataDir: "/old/.gemini/antigravity" },
        codex: { detected: false, enabled: false, dataDir: null },
      },
    });

    // User explicitly disables antigravity (e.g. via Desktop GUI or config.json)
    const cfg = repo.loadConfig();
    cfg.harnesses.antigravity = {
      detected: true,
      enabled: false,
      dataDir: "/old/.gemini/antigravity",
    };
    cfg.harnesses.kimi = {
      detected: false,
      enabled: true,
      dataDir: null,
    };
    repo.saveConfig(cfg);

    // Re-running init with newly detected harnesses updates detection metadata but preserves user enabled flags
    const reinit = await repo.init({
      detectedHarnesses: {
        antigravity: { detected: true, enabled: true, dataDir: "/new/.gemini/antigravity" },
        codex: { detected: true, enabled: true, dataDir: "/new/.codex" },
        kimi: { detected: false, enabled: false, dataDir: null },
        "claude-code": { detected: true, enabled: true, dataDir: "/new/.claude" },
      },
    });

    expect(reinit.alreadyInitialized).toBe(true);
    expect(reinit.config.harnesses.antigravity?.detected).toBe(true);
    expect(reinit.config.harnesses.antigravity?.dataDir).toBe("/new/.gemini/antigravity");
    expect(reinit.config.harnesses.antigravity?.enabled).toBe(false);

    expect(reinit.config.harnesses.codex?.detected).toBe(true);
    expect(reinit.config.harnesses.codex?.dataDir).toBe("/new/.codex");
    expect(reinit.config.harnesses.codex?.enabled).toBe(false);

    expect(reinit.config.harnesses.kimi?.enabled).toBe(true);
    expect(reinit.config.harnesses["claude-code"]?.enabled).toBe(true);
  });

  test("fast metadata-only listSessions() matches getSession() counts and lastTurnAt without reading earlier turns, context.md, or merge JSON", async () => {
    const humaHome = createTempDir("huma-fast-list-home-");
    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-fast" });

    // Session A: 0 turns, 0 artifacts, 0 merges -> lastTurnAt must be null
    const emptyMeta = await repo.createSession({
      projectFingerprint: GLOBAL_PROJECT_FINGERPRINT,
      title: "Empty Session",
      slug: "empty-session",
      sourceHarness: "manual",
    });

    // Session B: 3 turns, nested artifacts, and 2 merge records (.json + .yaml)
    const richMeta = await repo.createSession({
      projectFingerprint: GLOBAL_PROJECT_FINGERPRINT,
      title: "Rich Session",
      slug: "rich-session",
      sourceHarness: "codex",
    });
    const t1 = await repo.appendTurn(GLOBAL_PROJECT_FINGERPRINT, richMeta.slug, {
      role: "user",
      content: "Turn 1",
      createdAt: "2026-12-03T01:00:00.000Z",
    });
    await repo.appendTurn(GLOBAL_PROJECT_FINGERPRINT, richMeta.slug, {
      role: "assistant",
      content: "Turn 2",
      createdAt: "2026-12-03T01:01:00.000Z",
    });
    const t3 = await repo.appendTurn(GLOBAL_PROJECT_FINGERPRINT, richMeta.slug, {
      role: "user",
      content: "Turn 3",
      createdAt: "2026-12-03T01:05:30.000Z",
    });
    await repo.writeArtifact(GLOBAL_PROJECT_FINGERPRINT, richMeta.slug, "notes/design.md", "# Design\n");
    await repo.writeArtifact(GLOBAL_PROJECT_FINGERPRINT, richMeta.slug, "plan.md", "# Plan\n");

    const sessionBase = join(
      repo.paths.projectsDir,
      GLOBAL_PROJECT_FINGERPRINT,
      "sessions",
      richMeta.slug,
    );
    writeFileSync(
      join(sessionBase, "merges", "001_merge.json"),
      JSON.stringify({
        schemaVersion: 1,
        id: "m1",
        mergedAt: "2026-12-03T01:06:00.000Z",
        baseCommit: "aaa",
        oursBranch: "main",
        oursCommit: "bbb",
        theirsBranch: "device/b",
        theirsCommit: "ccc",
        strategy: "structural",
        llmProvider: null,
        conflictsResolved: [],
        summary: "ok",
      }),
      "utf-8",
    );
    writeFileSync(join(sessionBase, "merges", "002_merge.yaml"), "NOT_VALID_MERGE_SCHEMA: true\n", "utf-8");
    // Corrupt earlier turn #1 AND verify listSessions NEVER parses earlier turns or merges!
    writeFileSync(join(sessionBase, "turns", t1.filename), "{INVALID JSON EARLIER TURN", "utf-8");

    // Session C: corrupted last turn JSON -> falls back gracefully to meta.updatedAt
    const corruptLastMeta = await repo.createSession({
      projectFingerprint: GLOBAL_PROJECT_FINGERPRINT,
      title: "Corrupt Last Turn Session",
      slug: "corrupt-last-session",
      sourceHarness: "claude-code",
    });
    const tc = await repo.appendTurn(GLOBAL_PROJECT_FINGERPRINT, corruptLastMeta.slug, {
      role: "user",
      content: "Will corrupt",
      createdAt: "2026-12-03T02:00:00.000Z",
    });
    const corruptSessionBase = join(
      repo.paths.projectsDir,
      GLOBAL_PROJECT_FINGERPRINT,
      "sessions",
      corruptLastMeta.slug,
    );
    writeFileSync(join(corruptSessionBase, "turns", tc.filename), "{NOT VALID JSON", "utf-8");

    const summaries = repo.listSessions({ all: true });
    expect(summaries).toHaveLength(3);

    const bySlug = new Map(summaries.map((s) => [s.meta.slug, s]));
    const emptySummary = bySlug.get(emptyMeta.slug)!;
    expect(emptySummary.turnCount).toBe(0);
    expect(emptySummary.artifactCount).toBe(0);
    expect(emptySummary.mergeCount).toBe(0);
    expect(emptySummary.lastTurnAt).toBeNull();

    const richSummary = bySlug.get(richMeta.slug)!;
    expect(richSummary.turnCount).toBe(3);
    expect(richSummary.artifactCount).toBe(2);
    expect(richSummary.mergeCount).toBe(2);
    expect(richSummary.lastTurnAt).toBe(t3.turn.createdAt);

    const corruptSummary = bySlug.get(corruptLastMeta.slug)!;
    expect(corruptSummary.turnCount).toBe(1);
    expect(corruptSummary.lastTurnAt).toBe(corruptSummary.meta.updatedAt);

    // Filtered listSessions({ projectFingerprint }) matches identical counts
    const filtered = repo.listSessions({ projectFingerprint: GLOBAL_PROJECT_FINGERPRINT });
    expect(filtered).toHaveLength(3);
    expect(filtered.find((s) => s.meta.slug === richMeta.slug)?.lastTurnAt).toBe(t3.turn.createdAt);
  });
});
