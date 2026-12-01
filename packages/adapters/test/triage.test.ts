import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { HumaRepository } from "@huma/core";
import {
  AdapterRegistry,
  AntigravityAdapter,
  classifyArtifact,
  collectAntigravityArtifacts,
  DEFAULT_MAX_ARTIFACT_BYTES,
  DEFAULT_MAX_FULL_TRANSCRIPT_BYTES,
  DEFAULT_TRIAGE_POLICY,
  filterTriagedArtifacts,
  type HarnessAdapter,
  ingestLiveSessions,
  shouldIncludeArtifact,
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

describe("Content Triage & Fast-Path Sync Filtering", () => {
  test("always keeps essential native session mirror files regardless of size", () => {
    const fiftyMiB = 50 * 1024 * 1024;
    const essentials = [
      ".huma-native/antigravity/conversation.db",
      ".huma-native/antigravity/conversation.pb",
      ".huma-native/antigravity/summary.json",
      ".huma-native/antigravity/transcript.jsonl",
      ".huma-native/agy-cli/conversation.db",
      ".huma-native/agy-cli/conversation.pb",
      ".huma-native/agy-cli/summary.json",
      ".huma-native/agy-cli/transcript.jsonl",
    ];

    for (const relPath of essentials) {
      const res = classifyArtifact(relPath, fiftyMiB);
      expect(res.category).toBe("essential");
      expect(res.include).toBe(true);
      expect(shouldIncludeArtifact(relPath, fiftyMiB)).toBe(true);
    }
  });

  test("handles redundant transcript_full.jsonl with 512 KiB threshold and opt-in overrides", () => {
    const path = ".huma-native/antigravity/transcript_full.jsonl";
    const cliPath = ".huma-native/agy-cli/transcript_full.jsonl";

    expect(DEFAULT_TRIAGE_POLICY.includeFullTranscript).toBe(false);
    expect(DEFAULT_TRIAGE_POLICY.maxFullTranscriptBytes).toBe(512 * 1024);

    // Path-only check without size skips by default
    const pathOnly = classifyArtifact(path);
    expect(pathOnly.category).toBe("redundant");
    expect(pathOnly.include).toBe(false);

    // Small full transcript <= 512 KiB retained for lossless truncated_fields resolution
    expect(shouldIncludeArtifact(cliPath, 131)).toBe(true);
    expect(shouldIncludeArtifact(path, DEFAULT_MAX_FULL_TRANSCRIPT_BYTES)).toBe(true);

    // Bloated full transcript > 512 KiB skipped by default
    const bloated = classifyArtifact(path, DEFAULT_MAX_FULL_TRANSCRIPT_BYTES + 1);
    expect(bloated.category).toBe("redundant");
    expect(bloated.include).toBe(false);
    expect(shouldIncludeArtifact(path, 25 * 1024 * 1024)).toBe(false);

    // Opt-in via policy option
    expect(shouldIncludeArtifact(path, 25 * 1024 * 1024, { includeFullTranscript: true })).toBe(
      true,
    );

    // Opt-in via HUMA_SYNC_FULL_TRANSCRIPT=1 env var
    expect(
      shouldIncludeArtifact(path, 25 * 1024 * 1024, {
        env: { HUMA_SYNC_FULL_TRANSCRIPT: "1" },
      }),
    ).toBe(true);
  });

  test("excludes junk OS/temp/log/cache/build files and directories", () => {
    const junkPaths = [
      ".DS_Store",
      "nested/.DS_Store",
      "Thumbs.db",
      "draft.tmp",
      "work.temp",
      "notes.bak",
      "plan.md.swp",
      "server.log",
      "module.pyc",
      "__pycache__/mod.txt",
      "node_modules/pkg/README.md",
      "dist/index.js",
      "build/output.txt",
      ".cache/state.json",
      "tmp/scratch.md",
      "temp/data.json",
      "downloads/report.md",
      "uploads/input.txt",
      "recordings/session.txt",
      "videos/clip.txt",
      "browser_sandbox/page.html",
      "browser_evidence/shot.png",
      "scratch/notes.md",
      "task-42/output.txt",
    ];

    for (const relPath of junkPaths) {
      const res = classifyArtifact(relPath, 256);
      expect(res.category, `expected ${relPath} to be junk`).toBe("junk");
      expect(res.include, `expected ${relPath} to be excluded`).toBe(false);
      expect(shouldIncludeArtifact(relPath, 256)).toBe(false);
    }
  });

  test("excludes non-essential media, archives, disk images, and native binaries", () => {
    const mediaAndArchivePaths = [
      "demo.mp4",
      "walkthrough.mov",
      "capture.webm",
      "clip.mkv",
      "screen.avi",
      "bundle.zip",
      "backup.tar",
      "release.tgz",
      "dump.tar.gz",
      "archive.7z",
      "files.rar",
      "installer.dmg",
      "image.iso",
      "tool.exe",
      "lib.dll",
      "libfoo.dylib",
      "libbar.so",
    ];

    for (const relPath of mediaAndArchivePaths) {
      const res = classifyArtifact(relPath, 1024);
      expect(res.category, `expected ${relPath} to be media-or-archive`).toBe("media-or-archive");
      expect(res.include, `expected ${relPath} to be excluded`).toBe(false);
    }
  });

  test("enforces 10 MiB size cap on non-essential artifacts with env and option overrides", () => {
    expect(DEFAULT_MAX_ARTIFACT_BYTES).toBe(10 * 1024 * 1024);

    // Normal user artifacts within cap are included
    expect(classifyArtifact("architecture.md", 4096)).toMatchObject({
      category: "user",
      include: true,
    });
    expect(shouldIncludeArtifact("diagram.png", 4 * 1024 * 1024)).toBe(true);
    expect(shouldIncludeArtifact("spec.pdf", DEFAULT_MAX_ARTIFACT_BYTES)).toBe(true);

    // Exceeding default 10 MiB cap -> oversized & excluded
    const oversized = classifyArtifact("huge-dump.json", DEFAULT_MAX_ARTIFACT_BYTES + 1);
    expect(oversized.category).toBe("oversized");
    expect(oversized.include).toBe(false);

    // Opt-out via includeLargeArtifacts: true
    expect(
      shouldIncludeArtifact("huge-dump.json", 25 * 1024 * 1024, { includeLargeArtifacts: true }),
    ).toBe(true);

    // Custom cap via HUMA_MAX_ARTIFACT_BYTES env var
    expect(
      shouldIncludeArtifact("medium.json", 2048, {
        env: { HUMA_MAX_ARTIFACT_BYTES: "1024" },
      }),
    ).toBe(false);
    expect(
      shouldIncludeArtifact("medium.json", 2048, {
        env: { HUMA_MAX_ARTIFACT_BYTES: "4096" },
      }),
    ).toBe(true);
  });

  test("collectAntigravityArtifacts applies triage rules before reading junk, media, and oversized files", () => {
    const brainDir = createTempDir("huma-triage-brain-");

    // Useful user artifacts
    writeFileSync(join(brainDir, "design.md"), "# Architecture\n");
    writeFileSync(join(brainDir, "screenshot.png"), new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3]));
    // Oversized user artifact (exceeds custom 256-byte cap in this test)
    writeFileSync(join(brainDir, "huge.json"), "x".repeat(512));
    // Junk files & media/archives
    writeFileSync(join(brainDir, "debug.log"), "noisy log");
    writeFileSync(join(brainDir, "temp.tmp"), "tmp");
    writeFileSync(join(brainDir, "Thumbs.db"), "thumbs");
    writeFileSync(join(brainDir, "recording.mp4"), "video");
    writeFileSync(join(brainDir, "bundle.zip"), "zip");
    // Junk directories (including nested)
    for (const dirName of ["node_modules", "dist", "build", "recordings", "videos", "scratch", "task-7"]) {
      mkdirSync(join(brainDir, dirName), { recursive: true });
      writeFileSync(join(brainDir, dirName, "ignored.md"), "ignore me");
    }
    mkdirSync(join(brainDir, "sub", "tmp"), { recursive: true });
    writeFileSync(join(brainDir, "sub", "tmp", "nested.md"), "ignore nested tmp");
    writeFileSync(join(brainDir, "sub", "notes.md"), "keep nested user markdown");

    const collected = collectAntigravityArtifacts(brainDir, { maxArtifactBytes: 256 });
    expect(collected.map((a) => a.relativeName)).toEqual([
      "design.md",
      "screenshot.png",
      "sub/notes.md",
    ]);

    // With includeLargeArtifacts: true, huge.json is included too (junk & media remain excluded)
    const withLarge = collectAntigravityArtifacts(brainDir, {
      maxArtifactBytes: 256,
      includeLargeArtifacts: true,
    });
    expect(withLarge.map((a) => a.relativeName)).toEqual([
      "design.md",
      "huge.json",
      "screenshot.png",
      "sub/notes.md",
    ]);
  });

  test("ingestLiveSessions filters exported artifacts, reports artifactsSkipped, and fast-skips unchanged sessions", async () => {
    const humaHome = createTempDir("huma-triage-repo-");
    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-triage", blobThresholdBytes: 1024 * 1024 });

    let exportCalls = 0;
    let sessionUpdatedAt = "2026-01-15T10:00:00.000Z";
    const bloatedFullTranscript = new Uint8Array(600 * 1024); // 600 KiB (> 512 KiB)
    bloatedFullTranscript.fill(0x61);

    const mockAdapter: HarnessAdapter = {
      id: "claude-code",
      displayName: "Mock Claude",
      async detect() {
        return { harness: "claude-code", displayName: "Mock Claude", detected: true, dataDir: "/tmp" };
      },
      async listSessions() {
        return [
          {
            harness: "claude-code",
            conversationId: "conv-triage-1",
            title: "Triage & Fast-Skip Test",
            projectPath: null,
            workspacePaths: [],
            updatedAt: sessionUpdatedAt,
            hasTranscript: true,
          },
        ];
      },
      async exportSession() {
        exportCalls += 1;
        return {
          meta: {
            title: "Triage & Fast-Skip Test",
            sourceHarness: "claude-code",
            sourceConversationId: "conv-triage-1",
            codeCommitSha: null,
            codeBranch: null,
            tags: ["claude-code"],
            createdAt: "2026-01-15T09:50:00.000Z",
            updatedAt: sessionUpdatedAt,
          },
          projectPath: null,
          turns: [
            {
              sequence: 1,
              stepIndex: 0,
              role: "user",
              content: "Summarize sync performance bottlenecks.",
              createdAt: "2026-01-15T09:55:00.000Z",
            },
          ],
          artifacts: [
            {
              relativeName: "plan.md",
              content: new TextEncoder().encode("# Sync Plan\n"),
            },
            {
              relativeName: ".huma-native/antigravity/conversation.db",
              content: new Uint8Array(2048).fill(0x53),
            },
            {
              relativeName: ".huma-native/antigravity/transcript_full.jsonl",
              content: bloatedFullTranscript,
            },
            {
              relativeName: "recording.mp4",
              content: new Uint8Array(2048),
            },
            {
              relativeName: "debug.log",
              content: new TextEncoder().encode("noisy log\n"),
            },
          ],
        };
      },
    };

    const registry = new AdapterRegistry().register(mockAdapter);

    // 1. First ingest filters out bloated transcript_full.jsonl, recording.mp4, and debug.log
    const ingest1 = await ingestLiveSessions(registry, repo, { all: true });
    expect(exportCalls).toBe(1);
    expect(ingest1.created).toBe(1);
    expect(ingest1.totalArtifactsWritten).toBe(2);
    expect(ingest1.artifactsSkipped).toBe(3);

    const slug = ingest1.imported[0]!.session.slug;
    const detail = repo.getSession("_global", slug)!;
    expect(detail.artifacts.sort()).toEqual([
      ".huma-native/antigravity/conversation.db",
      "plan.md",
    ]);

    // 2. Second ingest with unchanged timestamp fast-skips exportSession completely!
    const ingest2 = await ingestLiveSessions(registry, repo, { all: true });
    expect(exportCalls).toBe(1); // ZERO new exportSession() calls!
    expect(ingest2.unchanged).toBe(1);
    expect(ingest2.created).toBe(0);
    expect(ingest2.updated).toBe(0);
    expect(ingest2.artifactsSkipped).toBe(0);

    // 3. forceReingest: true bypasses fast-skip
    const ingest3 = await ingestLiveSessions(registry, repo, {
      all: true,
      forceReingest: true,
    });
    expect(exportCalls).toBe(2);
    expect(ingest3.unchanged).toBe(1);
    expect(ingest3.artifactsSkipped).toBe(3);

    // 4. Opting into includeFullTranscript: true imports the 600 KiB transcript_full.jsonl
    const ingest4 = await ingestLiveSessions(registry, repo, {
      all: true,
      includeFullTranscript: true,
    });
    expect(exportCalls).toBe(3);
    expect(ingest4.updated).toBe(1);
    expect(ingest4.totalArtifactsWritten).toBe(1);
    expect(ingest4.artifactsSkipped).toBe(2); // recording.mp4 + debug.log still skipped
    expect(repo.getSession("_global", slug)!.artifacts).toContain(
      ".huma-native/antigravity/transcript_full.jsonl",
    );

    // 5. Updating session timestamp triggers normal incremental re-export
    sessionUpdatedAt = "2026-01-15T10:05:00.000Z";
    const ingest5 = await ingestLiveSessions(registry, repo, { all: true });
    expect(exportCalls).toBe(4);
    expect(ingest5.artifactsSkipped).toBe(3);
  });

  test("Antigravity fast-skip catches direct transcript.jsonl edits and missing native mirror upgrades", async () => {
    const homeDir = createTempDir("huma-agy-fastskip-home-");
    const humaHome = createTempDir("huma-agy-fastskip-repo-");
    const projDir = join(createTempDir("huma-agy-fastskip-proj-"), "app");
    mkdirSync(projDir, { recursive: true });

    const convId = "77777777-8888-9999-aaaa-bbbbbbbbbbbb";
    const agyDir = join(homeDir, ".gemini", "antigravity");
    const logsDir = join(agyDir, "brain", convId, ".system_generated", "logs");
    mkdirSync(logsDir, { recursive: true });

    const db = new Database(join(agyDir, "conversation_summaries.db"));
    db.exec(`
      CREATE TABLE conversation_summaries (
        conversation_id text PRIMARY KEY,
        title text NOT NULL DEFAULT "",
        preview text NOT NULL DEFAULT "",
        step_count integer NOT NULL DEFAULT 0,
        last_modified_time datetime NOT NULL,
        workspace_uris text NOT NULL,
        status text NOT NULL DEFAULT "",
        source text NOT NULL DEFAULT "",
        project_id text NOT NULL DEFAULT "",
        agent_name text NOT NULL DEFAULT "",
        parent_conversation_id text NOT NULL DEFAULT "",
        nesting_depth integer NOT NULL DEFAULT 0
      );
    `);
    db.query(
      `INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?, '', ?, '', '', 0)`,
    ).run(
      convId,
      "Fast Skip Guard",
      "Verify transcript mtime check",
      1,
      "2026-01-10 08:00:00+00:00",
      JSON.stringify([pathToFileURL(projDir).toString()]),
      "CASCADE_RUN_STATUS_IDLE",
      "proj-1",
    );
    db.close();

    const transcriptPath = join(logsDir, "transcript.jsonl");
    const turn0 = JSON.stringify({
      step_index: 0,
      source: "USER_EXPLICIT",
      type: "USER_INPUT",
      status: "DONE",
      created_at: "2026-01-10T08:00:00Z",
      content: "<USER_REQUEST>\nInitial turn\n</USER_REQUEST>",
    });
    writeFileSync(transcriptPath, `${turn0}\n`);

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a" });
    const adapter = new AntigravityAdapter({ homeDir });
    const registry = new AdapterRegistry().register(adapter);

    const first = await ingestLiveSessions(registry, repo, { all: true });
    expect(first.created).toBe(1);
    expect(first.totalTurnsAdded).toBe(1);

    // Pause briefly so transcript edit gets a strictly newer mtime than meta.yaml
    await Bun.sleep(25);
    const turn1 = JSON.stringify({
      step_index: 1,
      source: "USER_EXPLICIT",
      type: "USER_INPUT",
      status: "DONE",
      created_at: "2026-01-10T08:01:00Z",
      content: "<USER_REQUEST>\nAppended without touching summaries DB\n</USER_REQUEST>",
    });
    writeFileSync(transcriptPath, `${turn0}\n${turn1}\n`);

    const second = await ingestLiveSessions(registry, repo, { all: true });
    expect(second.updated).toBe(1);
    expect(second.totalTurnsAdded).toBe(1);

    // Verify filterTriagedArtifacts helper directly as well
    const sampleFilter = filterTriagedArtifacts([
      { relativeName: "notes.md", content: new Uint8Array(10) },
      { relativeName: "clip.mp4", content: new Uint8Array(10) },
      { relativeName: ".DS_Store", content: new Uint8Array(10) },
    ]);
    expect(sampleFilter.included.map((a) => a.relativeName)).toEqual(["notes.md"]);
    expect(sampleFilter.skipped.map((s) => s.artifact.relativeName)).toEqual([
      "clip.mp4",
      ".DS_Store",
    ]);
  });

  test("fast-skip does NOT skip v0.2.2 summary.json-only sessions upgrading to .db, HUMA_SYNC_FULL_TRANSCRIPT=1 env opt-in, or edited brain artifacts", async () => {
    const savedFullEnv = process.env.HUMA_SYNC_FULL_TRANSCRIPT;
    try {
      // 1. Regression: v0.2.2 tracked session already has `.huma-native/antigravity/summary.json`
      //    and `transcript.jsonl`, while `conversations/<id>.db` exists on disk -> MUST re-export!
      const homeDir = createTempDir("huma-agy-upgrade-home-");
      const humaHome = createTempDir("huma-agy-upgrade-repo-");
      const agyDir = join(homeDir, ".gemini", "antigravity");
      const convId = "88888888-1111-2222-3333-444444444444";
      const brainConvDir = join(agyDir, "brain", convId);
      mkdirSync(join(agyDir, "conversations"), { recursive: true });
      mkdirSync(join(brainConvDir, ".system_generated", "logs"), { recursive: true });

      const dbPath = join(agyDir, "conversations", `${convId}.db`);
      writeFileSync(dbPath, new TextEncoder().encode("SQLite format 3\0mock-db-bytes"));
      writeFileSync(join(brainConvDir, "design.md"), "# Design v1\n");

      const repo = new HumaRepository({ humaHome });
      await repo.init({ deviceId: "mac-upgrade", blobThresholdBytes: 1024 * 1024 });

      const fixedTimestamp = "2026-01-12T08:00:00.000Z";
      let exportCalls = 0;
      let emitDbArtifact = false;

      const upgradeAdapter = {
        id: "antigravity" as const,
        displayName: "Mock Antigravity Upgrade",
        antigravityDir: agyDir,
        async detect() {
          return {
            harness: "antigravity" as const,
            displayName: "Mock Antigravity Upgrade",
            detected: true,
            dataDir: agyDir,
          };
        },
        async listSessions() {
          return [
            {
              harness: "antigravity" as const,
              conversationId: convId,
              title: "v0.2.2 Upgrade Session",
              projectPath: null,
              workspacePaths: [],
              updatedAt: fixedTimestamp,
              hasTranscript: true,
            },
          ];
        },
        async exportSession() {
          exportCalls += 1;
          const artifacts = [
            {
              relativeName: "design.md",
              content: new Uint8Array(
                await Bun.file(join(brainConvDir, "design.md")).arrayBuffer(),
              ),
            },
            {
              relativeName: ".huma-native/antigravity/summary.json",
              content: new TextEncoder().encode('{"title":"v0.2.2 Upgrade Session"}\n'),
            },
            {
              relativeName: ".huma-native/antigravity/transcript.jsonl",
              content: new TextEncoder().encode('{"step_index":0}\n'),
            },
            {
              relativeName: ".huma-native/antigravity/transcript_full.jsonl",
              content: new Uint8Array(600 * 1024).fill(0x7a),
            },
          ];
          if (emitDbArtifact) {
            artifacts.push({
              relativeName: ".huma-native/antigravity/conversation.db",
              content: new TextEncoder().encode("SQLite format 3\0mock-db-bytes"),
            });
          }
          return {
            meta: {
              title: "v0.2.2 Upgrade Session",
              sourceHarness: "antigravity" as const,
              sourceConversationId: convId,
              codeCommitSha: null,
              codeBranch: null,
              tags: ["antigravity"],
              createdAt: fixedTimestamp,
              updatedAt: fixedTimestamp,
            },
            projectPath: null,
            turns: [
              {
                sequence: 1,
                stepIndex: 0,
                role: "user" as const,
                content: "Initial v0.2.2 turn",
                createdAt: fixedTimestamp,
              },
            ],
            artifacts,
          };
        },
      };

      const registry = new AdapterRegistry().register(upgradeAdapter);

      // Step A: Initial ingest simulates v0.2.2 (tracks summary.json + transcript.jsonl, NO conversation.db!)
      const ingestV022 = await ingestLiveSessions(registry, repo, { all: true });
      expect(exportCalls).toBe(1);
      expect(ingestV022.created).toBe(1);
      const slug = ingestV022.imported[0]!.session.slug;
      expect(repo.getSession("_global", slug)!.artifacts).not.toContain(
        ".huma-native/antigravity/conversation.db",
      );

      // Step B: Upgrade to v0.2.3 (now adapter emits conversation.db) — even though summary.json is already
      // under `.huma-native/` and `updatedAt` is identical, fast-skip MUST NOT fire because `conversation.db` is missing!
      emitDbArtifact = true;
      const ingestUpgrade = await ingestLiveSessions(registry, repo, { all: true });
      expect(exportCalls).toBe(2);
      expect(ingestUpgrade.updated).toBe(1);
      expect(repo.getSession("_global", slug)!.artifacts).toContain(
        ".huma-native/antigravity/conversation.db",
      );

      // Step C: Now that conversation.db IS tracked and nothing changed on disk, fast-skip fires cleanly!
      const ingestFastSkipped = await ingestLiveSessions(registry, repo, { all: true });
      expect(exportCalls).toBe(2);
      expect(ingestFastSkipped.unchanged).toBe(1);

      // Step D: Editing user brain artifact `design.md` without touching `updatedAt` bypasses fast-skip!
      await Bun.sleep(25);
      writeFileSync(join(brainConvDir, "design.md"), "# Design v2 — updated in-place\n");
      const ingestBrainEdit = await ingestLiveSessions(registry, repo, { all: true });
      expect(exportCalls).toBe(3);
      expect(ingestBrainEdit.updated).toBe(1);
      expect(
        new TextDecoder().decode(repo.readArtifact("_global", slug, "design.md")!.content),
      ).toContain("Design v2");

      // Step E: Setting `HUMA_SYNC_FULL_TRANSCRIPT=1` bypasses fast-skip and ingests previously skipped 600 KiB full transcript!
      process.env.HUMA_SYNC_FULL_TRANSCRIPT = "1";
      const ingestEnvOptIn = await ingestLiveSessions(registry, repo, { all: true });
      expect(exportCalls).toBe(4);
      expect(ingestEnvOptIn.updated).toBe(1);
      expect(repo.getSession("_global", slug)!.artifacts).toContain(
        ".huma-native/antigravity/transcript_full.jsonl",
      );
    } finally {
      if (savedFullEnv === undefined) {
        delete process.env.HUMA_SYNC_FULL_TRANSCRIPT;
      } else {
        process.env.HUMA_SYNC_FULL_TRANSCRIPT = savedFullEnv;
      }
    }
  });
});
