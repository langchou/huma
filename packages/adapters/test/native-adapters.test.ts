import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { HumaRepository } from "@huma/core";
import {
  AdapterRegistry,
  ANTIGRAVITY_NATIVE_PB_KEY,
  AntigravityAdapter,
  checkoutRefOrSession,
  ClaudeCodeAdapter,
  CodexAdapter,
  encodeClaudeProjectPath,
  ingestLiveSessions,
  readAntigravitySummaries,
} from "../src/index.ts";

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), prefix)));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("Native Bidirectional Harness Adapters (Claude Code, Codex CLI & Antigravity Mirror)", () => {
  test("Claude Code: ingests JSONL transcripts and restores native resumable JSONL on another machine", async () => {
    const homeA = createTempDir("huma-claude-home-a-");
    const homeB = createTempDir("huma-claude-home-b-");
    const humaHome = createTempDir("huma-claude-repo-");
    const projDirA = join(createTempDir("huma-claude-proj-a-"), "payments");
    const projDirB = join(createTempDir("huma-claude-proj-b-"), "payments");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const sessionId = "123e4567-e89b-42d3-a456-426614174000";
    const claudeProjDirA = join(homeA, ".claude", "projects", encodeClaudeProjectPath(projDirA));
    mkdirSync(claudeProjDirA, { recursive: true });

    writeFileSync(
      join(claudeProjDirA, `${sessionId}.jsonl`),
      [
        JSON.stringify({
          uuid: "u-1",
          parentUuid: null,
          isSidechain: false,
          sessionId,
          cwd: projDirA,
          timestamp: "2026-12-01T10:00:00.000Z",
          type: "user",
          message: { role: "user", content: "Design idempotent webhook retries." },
        }),
        JSON.stringify({
          uuid: "u-2",
          parentUuid: "u-1",
          isSidechain: false,
          sessionId,
          cwd: projDirA,
          timestamp: "2026-12-01T10:01:00.000Z",
          type: "assistant",
          message: {
            role: "assistant",
            model: "claude-sonnet-4-5",
            content: [
              { type: "thinking", thinking: "Need exponential backoff + dedupe key." },
              { type: "text", text: "Store event_id with a unique constraint before processing." },
            ],
            usage: { input_tokens: 500, output_tokens: 120 },
          },
        }),
      ].join("\n") + "\n",
    );

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a" });

    const adapterA = new ClaudeCodeAdapter({ homeDir: homeA });
    const regA = new AdapterRegistry().register(adapterA);
    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    expect(ingest.created).toBe(1);
    expect(ingest.totalTurnsAdded).toBe(2);
    await repo.commit({ all: true, message: "Capture Claude session" });

    // Restore natively onto Machine B with a different project directory path
    const adapterB = new ClaudeCodeAdapter({ homeDir: homeB });
    const regB = new AdapterRegistry().register(adapterB);
    const slug = ingest.imported[0]!.session.slug;

    const restored = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "claude-code",
    });
    expect(restored.kind).toBe("session_restored");
    if (restored.kind !== "session_restored") throw new Error("unexpected");

    expect(restored.restore.mode).toBe("native");
    expect(restored.restore.conversationId).toBe(sessionId);
    expect(restored.restore.nativePath).toBe(
      join(homeB, ".claude", "projects", encodeClaudeProjectPath(projDirB), `${sessionId}.jsonl`),
    );
    expect(existsSync(restored.restore.nativePath!)).toBe(true);
    expect(restored.restore.launchCommand).toContain(`claude --resume ${sessionId}`);

    // Machine B's ClaudeCodeAdapter can re-parse the restored native JSONL cleanly
    const listedB = await adapterB.listSessions({ projectPath: projDirB });
    expect(listedB).toHaveLength(1);
    expect(listedB[0]!.conversationId).toBe(sessionId);
    const exportedB = await adapterB.exportSession(sessionId);
    expect(exportedB.turns).toHaveLength(2);
    expect(exportedB.turns[1]!.thinking).toContain("exponential backoff");

    // Collision guard refuses overwrite without --force, succeeds with --force
    await expect(
      checkoutRefOrSession(regB, repo, { target: slug, cwd: projDirB, to: "claude-code" }),
    ).rejects.toThrow(/--force/);

    const forced = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "claude-code",
      force: true,
    });
    expect(forced.kind).toBe("session_restored");
  });

  test("Codex CLI: ingests rollout JSONL and restores native resumable rollout on another machine", async () => {
    const homeA = createTempDir("huma-codex-home-a-");
    const homeB = createTempDir("huma-codex-home-b-");
    const humaHome = createTempDir("huma-codex-repo-");
    const projDirA = join(createTempDir("huma-codex-proj-a-"), "worker-api");
    const projDirB = join(createTempDir("huma-codex-proj-b-"), "worker-api");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const sessionId = "223e4567-e89b-42d3-a456-426614174111";
    const rolloutDirA = join(homeA, ".codex", "sessions", "2026", "12", "01");
    mkdirSync(rolloutDirA, { recursive: true });

    writeFileSync(
      join(rolloutDirA, `rollout-2026-12-01T11-00-00-${sessionId}.jsonl`),
      [
        JSON.stringify({
          timestamp: "2026-12-01T11:00:00.000Z",
          type: "session_meta",
          payload: { id: sessionId, timestamp: "2026-12-01T11:00:00.000Z", cwd: projDirA },
        }),
        JSON.stringify({
          timestamp: "2026-12-01T11:00:05.000Z",
          type: "response_item",
          payload: {
            type: "message",
            role: "user",
            content: [{ type: "input_text", text: "Add rate limiting to the Hono gateway." }],
          },
        }),
        JSON.stringify({
          timestamp: "2026-12-01T11:00:10.000Z",
          type: "response_item",
          payload: {
            type: "message",
            role: "assistant",
            content: [{ type: "output_text", text: "Added sliding-window limiter middleware." }],
          },
        }),
      ].join("\n") + "\n",
    );

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a" });

    const adapterA = new CodexAdapter({ homeDir: homeA });
    const regA = new AdapterRegistry().register(adapterA);
    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    expect(ingest.created).toBe(1);
    expect(ingest.totalTurnsAdded).toBe(2);
    await repo.commit({ all: true, message: "Capture Codex session" });

    // Restore natively on Machine B
    const adapterB = new CodexAdapter({ homeDir: homeB });
    const regB = new AdapterRegistry().register(adapterB);
    const slug = ingest.imported[0]!.session.slug;

    const restored = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "codex",
    });
    expect(restored.kind).toBe("session_restored");
    if (restored.kind !== "session_restored") throw new Error("unexpected");

    expect(restored.restore.mode).toBe("native");
    expect(restored.restore.conversationId).toBe(sessionId);
    expect(restored.restore.nativePath).toBeTruthy();
    expect(existsSync(restored.restore.nativePath!)).toBe(true);
    expect(restored.restore.launchCommand).toContain(`codex resume ${sessionId}`);

    const listedB = await adapterB.listSessions({ projectPath: projDirB });
    expect(listedB).toHaveLength(1);
    const exportedB = await adapterB.exportSession(sessionId);
    expect(exportedB.turns).toHaveLength(2);
    expect(exportedB.turns[0]!.content).toContain("rate limiting");
  });

  test("Antigravity Native Mirror: captures .pb (via Blob Store) + summary + brain and safely restores on Machine B with remapped workspace URI", async () => {
    const homeA = createTempDir("huma-agy-mirror-a-");
    const homeB = createTempDir("huma-agy-mirror-b-");
    const humaHome = createTempDir("huma-agy-mirror-repo-");
    const projDirA = join(createTempDir("huma-agy-proj-a-"), "huma-app");
    const projDirB = join(createTempDir("huma-agy-proj-b-"), "huma-app");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const convId = "55555555-6666-7777-8888-999999999999";
    const agyDirA = join(homeA, ".gemini", "antigravity");
    const agyDirB = join(homeB, ".gemini", "antigravity");
    mkdirSync(join(agyDirA, "conversations"), { recursive: true });
    mkdirSync(join(agyDirA, "brain", convId, ".system_generated", "logs"), { recursive: true });
    mkdirSync(agyDirB, { recursive: true });

    // Seed Machine A with binary .pb (> 128 B threshold to exercise Blob Pointer separation!)
    const fakePbBytes = new Uint8Array(512);
    for (let i = 0; i < fakePbBytes.length; i += 1) fakePbBytes[i] = (i * 29) & 0xff;
    writeFileSync(join(agyDirA, "conversations", `${convId}.pb`), fakePbBytes);

    const rawTranscript =
      [
        JSON.stringify({
          step_index: 0,
          source: "USER_EXPLICIT",
          type: "USER_INPUT",
          status: "DONE",
          created_at: "2026-12-01T12:00:00Z",
          content: "<USER_REQUEST>\nMirror native Antigravity session.\n</USER_REQUEST>",
        }),
        JSON.stringify({
          step_index: 1,
          source: "MODEL",
          type: "PLANNER_RESPONSE",
          status: "DONE",
          created_at: "2026-12-01T12:01:00Z",
          model: "gemini-4-neon",
          content: "Mirrored safely with DB backup and path remapping.",
        }),
      ].join("\n") + "\n";

    writeFileSync(
      join(agyDirA, "brain", convId, ".system_generated", "logs", "transcript.jsonl"),
      rawTranscript,
    );
    writeFileSync(join(agyDirA, "brain", convId, "notes.md"), "# Architecture Notes\n");

    const dbA = new Database(join(agyDirA, "conversation_summaries.db"));
    dbA.exec(`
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
    dbA
      .query(
        `INSERT INTO conversation_summaries (
          conversation_id, title, preview, step_count, last_modified_time,
          workspace_uris, status, project_id, parent_conversation_id, nesting_depth
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        convId,
        "Native Mirror Test",
        "Mirror native Antigravity session.",
        2,
        "2026-12-01 12:01:00+00:00",
        JSON.stringify([pathToFileURL(projDirA).toString()]),
        "CASCADE_RUN_STATUS_IDLE",
        "proj-a",
        "",
        0,
      );
    dbA.close();

    // Seed Machine B with a pre-existing DB so we verify backup creation + safe upsert
    const dbBInit = new Database(join(agyDirB, "conversation_summaries.db"));
    dbBInit.exec(`
      CREATE TABLE conversation_summaries (
        conversation_id text PRIMARY KEY,
        title text NOT NULL DEFAULT "",
        preview text NOT NULL DEFAULT "",
        step_count integer NOT NULL DEFAULT 0,
        last_modified_time datetime NOT NULL,
        workspace_uris text NOT NULL,
        status text NOT NULL DEFAULT "",
        project_id text NOT NULL DEFAULT "",
        parent_conversation_id text NOT NULL DEFAULT "",
        nesting_depth integer NOT NULL DEFAULT 0
      );
    `);
    dbBInit.close();

    // Ingest on Machine A with small blob threshold (128 B)
    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    const adapterA = new AntigravityAdapter({ homeDir: homeA });
    const regA = new AdapterRegistry().register(adapterA);
    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    expect(ingest.created).toBe(1);
    await repo.commit({ all: true, message: "Capture Antigravity native mirror" });

    // Confirm .pb mirror artifact is stored cleanly
    const slug = ingest.imported[0]!.session.slug;
    const fp = ingest.imported[0]!.projectFingerprint;
    const snap = await repo.getSessionAtRef("HEAD", fp, slug);
    expect(snap?.artifacts.some((a) => a.relativeName === ANTIGRAVITY_NATIVE_PB_KEY)).toBe(true);

    // Restore natively onto Machine B with remapped target project path
    const adapterB = new AntigravityAdapter({ homeDir: homeB });
    const regB = new AdapterRegistry().register(adapterB);
    const restored = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "antigravity",
      mode: "native",
    });

    expect(restored.kind).toBe("session_restored");
    if (restored.kind !== "session_restored") throw new Error("unexpected");

    expect(restored.restore.mode).toBe("native");
    expect(restored.restore.conversationId).toBe(convId);
    expect(restored.restore.backupPath).toBeTruthy();
    expect(existsSync(restored.restore.backupPath!)).toBe(true);

    // Exact .pb bytes restored
    const restoredPb = new Uint8Array(
      readFileSync(join(agyDirB, "conversations", `${convId}.pb`)),
    );
    expect(restoredPb).toEqual(fakePbBytes);

    // Brain user artifact + raw transcript restored; internal .huma-native hidden from HANDOFF.md
    expect(readFileSync(join(agyDirB, "brain", convId, "notes.md"), "utf-8")).toBe(
      "# Architecture Notes\n",
    );
    expect(
      existsSync(join(agyDirB, "brain", convId, ".system_generated", "logs", "transcript.jsonl")),
    ).toBe(true);
    expect(
      restored.restore.handoffBundle.artifacts.some((a) =>
        a.relativeName.startsWith(".huma-native"),
      ),
    ).toBe(false);

    // conversation_summaries.db row upserted with Machine B's remapped workspace path
    const rowsB = readAntigravitySummaries(agyDirB);
    expect(rowsB).toHaveLength(1);
    expect(rowsB[0]!.conversationId).toBe(convId);
    expect(rowsB[0]!.title).toBe("Native Mirror Test");
    expect(rowsB[0]!.workspacePaths).toEqual([projDirB]);

    // Collision guard: modifying Machine B's .pb blocks overwrite without --force, succeeds with --force
    writeFileSync(join(agyDirB, "conversations", `${convId}.pb`), new Uint8Array([1, 2, 3]));
    await expect(
      checkoutRefOrSession(regB, repo, {
        target: slug,
        cwd: projDirB,
        to: "antigravity",
        mode: "native",
      }),
    ).rejects.toThrow(/--force/);

    const forced = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "antigravity",
      mode: "native",
      force: true,
    });
    expect(forced.kind).toBe("session_restored");
    expect(new Uint8Array(readFileSync(join(agyDirB, "conversations", `${convId}.pb`)))).toEqual(
      fakePbBytes,
    );
  });
});
