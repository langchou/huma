import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HumaRepository } from "@huma/core";
import {
  AdapterRegistry,
  checkoutRefOrSession,
  encodePiProjectPath,
  encodeWorkBuddyProjectPath,
  ingestLiveSessions,
  PiAdapter,
  PiDesktopAdapter,
  readPiDesktopDatabase,
  readWorkBuddySessionsDb,
  WorkBuddyAdapter,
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

describe("Native Bidirectional Harness Adapters (Pi CLI, Pi Desktop & WorkBuddy)", () => {
  test("Pi Coding Agent (pi): ingests tree-structured JSONL active branch and restores native resumable session on Machine B", async () => {
    const homeA = createTempDir("huma-pi-home-a-");
    const homeB = createTempDir("huma-pi-home-b-");
    const humaHome = createTempDir("huma-pi-repo-");
    const projDirA = join(createTempDir("huma-pi-proj-a-"), "edge-router");
    const projDirB = join(createTempDir("huma-pi-proj-b-"), "edge-router");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const sessionId = "01a20673-ecb8-734e-97fc-5b8b806c5895";
    const piSessionDirA = join(
      homeA,
      ".pi",
      "agent",
      "sessions",
      encodePiProjectPath(projDirA),
    );
    mkdirSync(piSessionDirA, { recursive: true });

    const jsonlFileA = join(piSessionDirA, `2026-12-01T08-00-00-000Z_${sessionId}.jsonl`);
    writeFileSync(
      jsonlFileA,
      [
        JSON.stringify({
          type: "session",
          version: 3,
          id: sessionId,
          timestamp: "2026-12-01T08:00:00.000Z",
          cwd: projDirA,
        }),
        JSON.stringify({
          type: "session_info",
          id: "info0001",
          parentId: null,
          timestamp: "2026-12-01T08:00:01.000Z",
          name: "Zero-copy WebSocket proxy",
        }),
        JSON.stringify({
          type: "model_change",
          id: "mc000001",
          parentId: "info0001",
          timestamp: "2026-12-01T08:00:02.000Z",
          provider: "anthropic",
          modelId: "claude-sonnet-4-5",
        }),
        JSON.stringify({
          type: "message",
          id: "user0001",
          parentId: "mc000001",
          timestamp: "2026-12-01T08:00:05.000Z",
          message: {
            role: "user",
            content: [{ type: "text", text: "Inspect src/proxy.ts and add backpressure handling." }],
            timestamp: 1796112005000,
          },
        }),
        // Abandoned earlier tree branch (should NOT appear in active branch export)
        JSON.stringify({
          type: "message",
          id: "dead0001",
          parentId: "user0001",
          timestamp: "2026-12-01T08:00:08.000Z",
          message: {
            role: "assistant",
            content: [{ type: "text", text: "Abandoned draft response from earlier fork." }],
            timestamp: 1796112008000,
          },
        }),
        // Active branch continuing from user0001
        JSON.stringify({
          type: "message",
          id: "asst0001",
          parentId: "user0001",
          timestamp: "2026-12-01T08:00:12.000Z",
          message: {
            role: "assistant",
            provider: "anthropic",
            model: "claude-sonnet-4-5",
            content: [
              { type: "thinking", thinking: "Read proxy.ts first to check socket highWaterMark." },
              {
                type: "toolCall",
                id: "call_read_1",
                name: "read",
                arguments: { path: "src/proxy.ts" },
              },
            ],
            usage: { input: 1200, output: 85, cacheRead: 400, totalTokens: 1685 },
            stopReason: "toolUse",
            timestamp: 1796112012000,
          },
        }),
        JSON.stringify({
          type: "message",
          id: "tres0001",
          parentId: "asst0001",
          timestamp: "2026-12-01T08:00:13.000Z",
          message: {
            role: "toolResult",
            toolCallId: "call_read_1",
            toolName: "read",
            content: [{ type: "text", text: "export function forwardSocket() {}" }],
            isError: false,
            timestamp: 1796112013000,
          },
        }),
        JSON.stringify({
          type: "message",
          id: "asst0002",
          parentId: "tres0001",
          timestamp: "2026-12-01T08:00:20.000Z",
          message: {
            role: "assistant",
            provider: "anthropic",
            model: "claude-sonnet-4-5",
            content: [
              {
                type: "thinking",
                thinking: "Pause readable side whenever writable.write() returns false.",
              },
              {
                type: "text",
                text: "Added drain listener and socket pause/resume backpressure control.",
              },
            ],
            usage: { input: 1500, output: 140, cacheRead: 1100, totalTokens: 2740 },
            stopReason: "stop",
            timestamp: 1796112020000,
          },
        }),
      ].join("\n") + "\n",
    );

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a" });

    const adapterA = new PiAdapter({ homeDir: homeA });
    const detectedA = await adapterA.detect();
    expect(detectedA.detected).toBe(true);

    const regA = new AdapterRegistry().register(adapterA);
    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    expect(ingest.created).toBe(1);
    expect(ingest.totalTurnsAdded).toBe(3); // user + tool_call + final assistant (abandoned branch skipped!)
    await repo.commit({ all: true, message: "Capture Pi CLI session" });

    const slug = ingest.imported[0]!.session.slug;
    expect(ingest.imported[0]!.session.title).toBe("Zero-copy WebSocket proxy");

    // Restore natively onto Machine B with remapped project path
    const adapterB = new PiAdapter({ homeDir: homeB });
    const regB = new AdapterRegistry().register(adapterB);

    const restored = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "pi",
    });
    expect(restored.kind).toBe("session_restored");
    if (restored.kind !== "session_restored") throw new Error("unexpected");

    expect(restored.restore.mode).toBe("native");
    expect(restored.restore.conversationId).toBe(sessionId);
    expect(restored.restore.nativePath).toContain(encodePiProjectPath(projDirB));
    expect(existsSync(restored.restore.nativePath!)).toBe(true);
    expect(restored.restore.launchCommand).toContain("pi --session");

    // Round-trip verification on Machine B
    const listedB = await adapterB.listSessions({ projectPath: projDirB });
    expect(listedB).toHaveLength(1);
    expect(listedB[0]!.conversationId).toBe(sessionId);
    expect(listedB[0]!.title).toBe("Zero-copy WebSocket proxy");

    const exportedB = await adapterB.exportSession(sessionId);
    expect(exportedB.projectPath).toBe(projDirB);
    expect(exportedB.turns).toHaveLength(3);
    expect(exportedB.turns.some((t) => t.content.includes("Abandoned draft"))).toBe(false);
    expect(exportedB.turns[1]!.type).toBe("tool_call");
    expect(exportedB.turns[1]!.toolCalls?.[0]?.name).toBe("read");
    expect(exportedB.turns[1]!.toolCalls?.[0]?.output).toBe("export function forwardSocket() {}");
    expect(exportedB.turns[2]!.thinking).toContain("Pause readable side");
    expect(exportedB.turns[2]!.usage?.cacheReadTokens).toBe(1100);

    // Collision guard blocks overwrite without --force, succeeds with --force
    await expect(
      checkoutRefOrSession(regB, repo, { target: slug, cwd: projDirB, to: "pi" }),
    ).rejects.toThrow(/--force/);

    const forced = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "pi",
      force: true,
    });
    expect(forced.kind).toBe("session_restored");

    // Handoff fallback mode
    const handoffRes = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "pi",
      mode: "handoff",
    });
    expect(handoffRes.kind).toBe("session_restored");
    if (handoffRes.kind === "session_restored") {
      expect(handoffRes.restore.mode).toBe("handoff");
      expect(existsSync(handoffRes.restore.handoffBundle.handoffPath)).toBe(true);
    }
  });

  test("Pi Desktop (pi-desktop): ingests pi.sqlite (WAL) + sessions/*.jsonl and restores native DB + JSONL on Machine B", async () => {
    const homeA = createTempDir("huma-pidesktop-home-a-");
    const homeB = createTempDir("huma-pidesktop-home-b-");
    const humaHome = createTempDir("huma-pidesktop-repo-");
    const projDirA = join(createTempDir("huma-pidesktop-proj-a-"), "studio-ui");
    const projDirB = join(createTempDir("huma-pidesktop-proj-b-"), "studio-ui");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const piDesktopA = join(homeA, ".pi-desktop");
    const piDesktopB = join(homeB, ".pi-desktop");
    mkdirSync(join(piDesktopA, "sessions"), { recursive: true });
    mkdirSync(piDesktopB, { recursive: true });

    const sessionId = "1c4c105a-24f8-4250-9cf5-33d1a556019c";
    const sqliteOnlyId = "2d5d216b-35a9-4361-8da6-44e2b667120d";

    // Seed Machine A pi.sqlite in WAL mode
    const dbA = new Database(join(piDesktopA, "pi.sqlite"));
    dbA.exec("PRAGMA journal_mode = WAL;");
    dbA.exec(`
      CREATE TABLE projects (
        id INTEGER PRIMARY KEY,
        path TEXT NOT NULL UNIQUE,
        name TEXT NOT NULL,
        pinned INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        last_opened_at INTEGER NOT NULL
      );
      CREATE TABLE sessions (
        id TEXT PRIMARY KEY,
        title TEXT NOT NULL DEFAULT '',
        project_id INTEGER REFERENCES projects(id) ON DELETE SET NULL,
        provider_id TEXT,
        model_id TEXT,
        mode TEXT NOT NULL DEFAULT 'agent',
        thinking_level TEXT NOT NULL DEFAULT 'high',
        permission_mode TEXT NOT NULL DEFAULT 'inherit',
        source TEXT,
        pinned INTEGER NOT NULL DEFAULT 0,
        last_seq INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
      );
      CREATE TABLE turns (
        id TEXT PRIMARY KEY,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        status TEXT NOT NULL DEFAULT 'completed',
        provider_id TEXT,
        model_id TEXT,
        error_code TEXT,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        usage_json TEXT,
        started_at INTEGER NOT NULL,
        ended_at INTEGER
      );
      CREATE TABLE messages (
        mid INTEGER PRIMARY KEY,
        id TEXT NOT NULL UNIQUE,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        turn_id TEXT REFERENCES turns(id) ON DELETE SET NULL,
        seq INTEGER NOT NULL,
        role TEXT NOT NULL,
        tool_name TEXT,
        is_error INTEGER NOT NULL DEFAULT 0,
        text TEXT,
        created_at INTEGER NOT NULL,
        UNIQUE (session_id, seq)
      );
    `);
    dbA
      .query(
        "INSERT INTO projects (id, path, name, pinned, created_at, last_opened_at) VALUES (1, ?, 'studio-ui', 0, 1796115000000, 1796115060000)",
      )
      .run(projDirA);
    dbA
      .query(
        "INSERT INTO sessions (id, title, project_id, model_id, mode, thinking_level, permission_mode, last_seq, created_at, updated_at) VALUES (?, ?, 1, 'gpt-5.4', 'agent', 'high', 'inherit', 3, 1796115000000, 1796115060000)",
      )
      .run(sessionId, "Command palette virtual list");

    // Second session stored with header-only JSONL + messages in SQLite
    dbA
      .query(
        "INSERT INTO sessions (id, title, project_id, model_id, mode, thinking_level, permission_mode, last_seq, created_at, updated_at) VALUES (?, ?, 1, 'gpt-5.4-mini', 'agent', 'off', 'inherit', 2, 1796114000000, 1796114050000)",
      )
      .run(sqliteOnlyId, "SQLite indexed fallback session");
    dbA
      .query(
        "INSERT INTO turns (id, session_id, status, model_id, input_tokens, output_tokens, started_at, ended_at) VALUES ('t-sql-1', ?, 'completed', 'gpt-5.4-mini', 310, 95, 1796114000000, 1796114050000)",
      )
      .run(sqliteOnlyId);
    dbA
      .query(
        "INSERT INTO messages (id, session_id, turn_id, seq, role, is_error, text, created_at) VALUES ('m-sql-1', ?, 't-sql-1', 1, 'user', 0, 'Check keyboard shortcuts', 1796114001000)",
      )
      .run(sqliteOnlyId);
    dbA
      .query(
        "INSERT INTO messages (id, session_id, turn_id, seq, role, is_error, text, created_at) VALUES ('m-sql-2', ?, 't-sql-1', 2, 'assistant', 0, 'Verified Cmd+K bindings.', 1796114005000)",
      )
      .run(sqliteOnlyId);
    dbA.close();

    // Seed primary session JSONL in ~/.pi-desktop/sessions/<sessionId>.jsonl
    writeFileSync(
      join(piDesktopA, "sessions", `${sessionId}.jsonl`),
      [
        JSON.stringify({
          type: "session",
          createdAt: "2026-12-01T08:50:00.000Z",
          schema: 1,
          sessionId,
        }),
        JSON.stringify({
          type: "message",
          id: "pd-m1",
          parentId: null,
          timestamp: "2026-12-01T08:50:05.000Z",
          message: {
            role: "user",
            content: [{ type: "text", text: "Virtualize the 10k-item command palette list." }],
            timestamp: 1796115005000,
          },
        }),
        JSON.stringify({
          type: "message",
          id: "pd-m2",
          parentId: "pd-m1",
          timestamp: "2026-12-01T08:50:20.000Z",
          message: {
            role: "assistant",
            model: "gpt-5.4",
            content: [
              { type: "thinking", thinking: "Compute visible window slice from scrollTop." },
              {
                type: "toolCall",
                id: "call_edit_palette",
                name: "edit_file",
                arguments: { path: "src/Palette.tsx" },
              },
              {
                type: "text",
                text: "Implemented fixed-row windowing with overscan=6.",
              },
            ],
            usage: { input: 920, output: 210, cacheRead: 300, totalTokens: 1130 },
            timestamp: 1796115020000,
          },
        }),
        JSON.stringify({
          type: "message",
          id: "pd-m3",
          parentId: "pd-m2",
          timestamp: "2026-12-01T08:50:22.000Z",
          message: {
            role: "toolResult",
            toolCallId: "call_edit_palette",
            toolName: "edit_file",
            content: [{ type: "text", text: "Updated src/Palette.tsx" }],
            isError: false,
            timestamp: 1796115022000,
          },
        }),
      ].join("\n") + "\n",
    );

    // Header-only JSONL for sqliteOnlyId (mimics Pi Desktop session where messages live in pi.sqlite)
    writeFileSync(
      join(piDesktopA, "sessions", `${sqliteOnlyId}.jsonl`),
      `${JSON.stringify({
        type: "session",
        createdAt: "2026-12-01T08:33:20.000Z",
        schema: 1,
        sessionId: sqliteOnlyId,
      })}\n`,
    );

    // Pre-seed Machine B with an existing pi.sqlite to verify pre-write backup creation
    const dbBInit = new Database(join(piDesktopB, "pi.sqlite"));
    dbBInit.exec("CREATE TABLE kv (ns TEXT NOT NULL, key TEXT NOT NULL, value_json TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (ns, key)) WITHOUT ROWID;");
    dbBInit.close();

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a" });

    const adapterA = new PiDesktopAdapter({ homeDir: homeA });
    const regA = new AdapterRegistry().register(adapterA);
    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    expect(ingest.created).toBe(2);
    await repo.commit({ all: true, message: "Capture Pi Desktop sessions" });

    const primaryImported = ingest.imported.find(
      (i) => i.session.sourceConversationId === sessionId,
    )!;
    expect(primaryImported).toBeTruthy();

    // Restore primary session onto Machine B with remapped workspace path
    const adapterB = new PiDesktopAdapter({ homeDir: homeB });
    const regB = new AdapterRegistry().register(adapterB);
    const restored = await checkoutRefOrSession(regB, repo, {
      target: primaryImported.session.slug,
      cwd: projDirB,
      to: "pi-desktop",
    });

    expect(restored.kind).toBe("session_restored");
    if (restored.kind !== "session_restored") throw new Error("unexpected");

    expect(restored.restore.mode).toBe("native");
    expect(restored.restore.conversationId).toBe(sessionId);
    expect(restored.restore.nativePath).toBe(join(piDesktopB, "sessions", `${sessionId}.jsonl`));
    expect(existsSync(restored.restore.nativePath!)).toBe(true);
    expect(restored.restore.backupPath).toBeTruthy();
    expect(existsSync(restored.restore.backupPath!)).toBe(true);

    // Verify Machine B pi.sqlite index rows and project path remapping
    const dbSnapB = readPiDesktopDatabase(piDesktopB);
    expect(dbSnapB.sessions).toHaveLength(1);
    expect(dbSnapB.sessions[0]!.id).toBe(sessionId);
    expect(dbSnapB.sessions[0]!.projectPath).toBe(projDirB);
    expect((dbSnapB.messagesBySession.get(sessionId) ?? []).length).toBeGreaterThanOrEqual(2);

    // Verify Machine B adapter round-trip discovery & export
    const listedB = await adapterB.listSessions({ projectPath: projDirB });
    expect(listedB).toHaveLength(1);
    expect(listedB[0]!.title).toBe("Command palette virtual list");

    const exportedB = await adapterB.exportSession(sessionId);
    expect(exportedB.projectPath).toBe(projDirB);
    expect(exportedB.turns).toHaveLength(2);
    expect(exportedB.turns[1]!.thinking).toContain("visible window slice");
    expect(exportedB.turns[1]!.toolCalls?.[0]?.name).toBe("edit_file");
    expect(exportedB.turns[1]!.toolCalls?.[0]?.output).toBe("Updated src/Palette.tsx");

    // Collision guard blocks overwrite without --force, succeeds with --force
    await expect(
      checkoutRefOrSession(regB, repo, {
        target: primaryImported.session.slug,
        cwd: projDirB,
        to: "pi-desktop",
      }),
    ).rejects.toThrow(/--force/);

    const forced = await checkoutRefOrSession(regB, repo, {
      target: primaryImported.session.slug,
      cwd: projDirB,
      to: "pi-desktop",
      force: true,
    });
    expect(forced.kind).toBe("session_restored");
  });

  test("WorkBuddy (workbuddy): ingests workbuddy.db + projects/<encoded>/*.jsonl, skips soft-deleted sessions, and restores natively on Machine B", async () => {
    const homeA = createTempDir("huma-wb-home-a-");
    const homeB = createTempDir("huma-wb-home-b-");
    const humaHome = createTempDir("huma-wb-repo-");
    const projDirA = join(createTempDir("huma-wb-proj-a-"), "courseware-hub");
    const projDirB = join(createTempDir("huma-wb-proj-b-"), "courseware-hub");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const wbDirA = join(homeA, ".workbuddy");
    const wbDirB = join(homeB, ".workbuddy");
    const wbProjDirA = join(wbDirA, "projects", encodeWorkBuddyProjectPath(projDirA));
    mkdirSync(wbProjDirA, { recursive: true });
    mkdirSync(wbDirB, { recursive: true });

    const activeSessionId = "2675e2b4-0140-453b-8afc-429bebd36ca1";
    const deletedSessionId = "b43dd0c2-b9fd-4c8f-ae95-e5d9d2943c82";

    // Seed Machine A workbuddy.db with one active session and one soft-deleted session (deleted_at > 0)
    const dbA = new Database(join(wbDirA, "workbuddy.db"));
    dbA.exec(`
      CREATE TABLE sessions (
        id TEXT PRIMARY KEY,
        cwd TEXT NOT NULL,
        user_id TEXT NOT NULL,
        title TEXT,
        custom_title TEXT,
        status TEXT NOT NULL DEFAULT 'Completed',
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        deleted_at INTEGER,
        is_playground INTEGER NOT NULL DEFAULT 0,
        source_mode TEXT,
        mode TEXT,
        model TEXT,
        last_activity_at INTEGER,
        transport TEXT NOT NULL DEFAULT 'local',
        unread INTEGER NOT NULL DEFAULT 0,
        space_id TEXT
      );
      CREATE TABLE workspaces (
        path TEXT PRIMARY KEY,
        last_opened_at INTEGER NOT NULL
      );
    `);
    dbA
      .query(
        "INSERT INTO sessions (id, cwd, user_id, title, status, created_at, updated_at, deleted_at, mode, model, last_activity_at, transport) VALUES (?, ?, 'user-a', 'Courseware Sync Architecture', 'completed', 1782812074852, 1782812889502, NULL, 'craft', 'kimi-k3-2', 1782812889502, 'local')",
      )
      .run(activeSessionId, projDirA);
    dbA
      .query(
        "INSERT INTO sessions (id, cwd, user_id, title, status, created_at, updated_at, deleted_at, mode, model, last_activity_at, transport) VALUES (?, ?, 'user-a', 'Deleted Draft', 'completed', 1782811000000, 1782811500000, 1782811600000, 'craft', 'kimi-k3-2', 1782811500000, 'local')",
      )
      .run(deletedSessionId, projDirA);
    dbA.close();

    // Seed active session JSONL + a sibling .file-rollback.ndjson (which must be ignored)
    writeFileSync(
      join(wbProjDirA, `${activeSessionId}.file-rollback.ndjson`),
      `${JSON.stringify({ snapshot: "ignore-me" })}\n`,
    );
    writeFileSync(
      join(wbProjDirA, `${deletedSessionId}.jsonl`),
      `${JSON.stringify({
        id: "del-1",
        timestamp: 1782811000000,
        type: "message",
        role: "user",
        content: [{ type: "input_text", text: "Should be skipped because deleted_at > 0" }],
        sessionId: deletedSessionId,
        cwd: projDirA,
      })}\n`,
    );
    writeFileSync(
      join(wbProjDirA, `${activeSessionId}.jsonl`),
      [
        JSON.stringify({
          type: "session-meta",
          id: "meta-1",
          sessionId: activeSessionId,
          timestamp: 1782812074852,
          meta: { "codebuddy.ai/hostKind": "workbuddy" },
        }),
        JSON.stringify({
          id: "wb-u1",
          timestamp: 1782812074921,
          type: "message",
          role: "user",
          content: [{ type: "input_text", text: "Add conflict-free CRDT sync for lesson slides." }],
          providerData: { agent: "craft" },
          sessionId: activeSessionId,
          cwd: projDirA,
        }),
        // Empty incomplete retry stub emitted by WorkBuddy before retry (must be ignored)
        JSON.stringify({
          id: "wb-stub",
          parentId: "wb-u1",
          timestamp: 1782812075100,
          type: "message",
          role: "assistant",
          status: "incomplete",
          content: [{ type: "output_text", text: "" }],
          providerData: { agent: "craft", error: "transient" },
          sessionId: activeSessionId,
          cwd: projDirA,
        }),
        JSON.stringify({
          timestamp: 1782812077442,
          type: "ai-title",
          aiTitle: "Courseware Sync Architecture",
          sessionId: activeSessionId,
          cwd: projDirA,
        }),
        JSON.stringify({
          id: "wb-r1",
          parentId: "wb-u1",
          timestamp: 1782812080000,
          type: "reasoning",
          content: [],
          rawContent: [
            { type: "reasoning_text", text: "Inspect slide schema before choosing Yjs map structure." },
          ],
          providerData: { model: "kimi-k3-2", agent: "craft" },
          sessionId: activeSessionId,
          cwd: projDirA,
        }),
        JSON.stringify({
          id: "wb-fc1",
          parentId: "wb-r1",
          timestamp: 1782812082000,
          type: "function_call",
          callId: "call_wb_schema",
          name: "read_file",
          arguments: JSON.stringify({ path: "src/slides.ts" }),
          providerData: { model: "kimi-k3-2", agent: "craft" },
          message: {
            usage: {
              input_tokens: 4200,
              output_tokens: 90,
              cache_read_input_tokens: 3800,
              total_tokens: 4290,
            },
          },
          sessionId: activeSessionId,
          cwd: projDirA,
        }),
        JSON.stringify({
          id: "wb-fcr1",
          parentId: "wb-fc1",
          timestamp: 1782812083000,
          type: "function_call_result",
          name: "read_file",
          callId: "call_wb_schema",
          status: "completed",
          output: { text: "export interface Slide { id: string; blocks: unknown[]; }" },
          sessionId: activeSessionId,
          cwd: projDirA,
        }),
        JSON.stringify({
          id: "wb-a1",
          parentId: "wb-fcr1",
          timestamp: 1782812095000,
          type: "message",
          role: "assistant",
          status: "completed",
          content: [
            {
              type: "output_text",
              text: "Modeled each Slide as a Y.Map keyed by slide.id with per-block Y.Array entries.",
            },
          ],
          providerData: { model: "kimi-k3-2", agent: "craft" },
          message: {
            usage: {
              input_tokens: 4600,
              output_tokens: 175,
              cache_read_input_tokens: 4100,
              total_tokens: 4775,
            },
          },
          sessionId: activeSessionId,
          cwd: projDirA,
        }),
      ].join("\n") + "\n",
    );

    // Seed Machine B workbuddy.db with Machine B's own signed-in user_id so we verify user_id preservation + backup
    const dbBInit = new Database(join(wbDirB, "workbuddy.db"));
    dbBInit.exec(`
      CREATE TABLE sessions (
        id TEXT PRIMARY KEY,
        cwd TEXT NOT NULL,
        user_id TEXT NOT NULL,
        title TEXT,
        custom_title TEXT,
        status TEXT NOT NULL DEFAULT 'Completed',
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        deleted_at INTEGER,
        is_playground INTEGER NOT NULL DEFAULT 0,
        source_mode TEXT,
        mode TEXT,
        model TEXT,
        last_activity_at INTEGER,
        transport TEXT NOT NULL DEFAULT 'local',
        unread INTEGER NOT NULL DEFAULT 0,
        space_id TEXT
      );
      CREATE TABLE workspaces (
        path TEXT PRIMARY KEY,
        last_opened_at INTEGER NOT NULL
      );
      INSERT INTO sessions (id, cwd, user_id, title, status, created_at, updated_at, transport)
      VALUES ('existing-b-sess', '/tmp/other', 'signed-in-user-b', 'Existing Session', 'completed', 1780000000000, 1780000000000, 'local');
    `);
    dbBInit.close();

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a" });

    const adapterA = new WorkBuddyAdapter({ homeDir: homeA });
    const regA = new AdapterRegistry().register(adapterA);
    const ingest = await ingestLiveSessions(regA, repo, { all: true });

    // Only activeSessionId is ingested; deletedSessionId is ignored
    expect(ingest.created).toBe(1);
    expect(ingest.totalTurnsAdded).toBe(3); // user + tool_call (with reasoning) + assistant answer
    await repo.commit({ all: true, message: "Capture WorkBuddy session" });

    const slug = ingest.imported[0]!.session.slug;

    // Restore natively onto Machine B with remapped project path
    const adapterB = new WorkBuddyAdapter({ homeDir: homeB });
    const regB = new AdapterRegistry().register(adapterB);
    const restored = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "workbuddy",
    });

    expect(restored.kind).toBe("session_restored");
    if (restored.kind !== "session_restored") throw new Error("unexpected");

    expect(restored.restore.mode).toBe("native");
    expect(restored.restore.conversationId).toBe(activeSessionId);
    expect(restored.restore.nativePath).toBe(
      join(wbDirB, "projects", encodeWorkBuddyProjectPath(projDirB), `${activeSessionId}.jsonl`),
    );
    expect(existsSync(restored.restore.nativePath!)).toBe(true);
    expect(restored.restore.backupPath).toBeTruthy();
    expect(existsSync(restored.restore.backupPath!)).toBe(true);

    // Verify Machine B workbuddy.db row has remapped cwd AND preserved Machine B's active user_id
    const dbRowsB = readWorkBuddySessionsDb(wbDirB);
    const restoredDbRow = dbRowsB.find((r) => r.id === activeSessionId);
    expect(restoredDbRow).toBeTruthy();
    expect(restoredDbRow!.cwd).toBe(projDirB);
    expect(restoredDbRow!.userId).toBe("signed-in-user-b");
    expect(restoredDbRow!.isDeleted).toBe(false);

    // Verify Machine B WorkBuddyAdapter round-trip list & export
    const listedB = await adapterB.listSessions({ projectPath: projDirB });
    expect(listedB).toHaveLength(1);
    expect(listedB[0]!.conversationId).toBe(activeSessionId);
    expect(listedB[0]!.title).toBe("Courseware Sync Architecture");

    const exportedB = await adapterB.exportSession(activeSessionId);
    expect(exportedB.projectPath).toBe(projDirB);
    expect(exportedB.turns).toHaveLength(3);
    expect(exportedB.turns[1]!.thinking).toContain("Yjs map structure");
    expect(exportedB.turns[1]!.toolCalls?.[0]?.name).toBe("read_file");
    expect(exportedB.turns[1]!.toolCalls?.[0]?.arguments).toEqual({ path: "src/slides.ts" });
    expect(exportedB.turns[1]!.toolCalls?.[0]?.output).toEqual({
      text: "export interface Slide { id: string; blocks: unknown[]; }",
    });
    expect(exportedB.turns[2]!.content).toContain("Modeled each Slide as a Y.Map");
    expect(exportedB.turns[2]!.usage?.cacheReadTokens).toBe(4100);

    // Collision guard blocks overwrite without --force, succeeds with --force
    await expect(
      checkoutRefOrSession(regB, repo, { target: slug, cwd: projDirB, to: "workbuddy" }),
    ).rejects.toThrow(/--force/);

    const forced = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "workbuddy",
      force: true,
    });
    expect(forced.kind).toBe("session_restored");
  });

  test("Cross-harness restore: Pi CLI session transfers natively into WorkBuddy and Pi Desktop", async () => {
    const homePi = createTempDir("huma-cross-pi-");
    const homeTarget = createTempDir("huma-cross-target-");
    const humaHome = createTempDir("huma-cross-repo-");
    const projDir = join(createTempDir("huma-cross-proj-"), "shared-service");
    mkdirSync(projDir, { recursive: true });

    const piSessDir = join(homePi, ".pi", "agent", "sessions", encodePiProjectPath(projDir));
    mkdirSync(piSessDir, { recursive: true });

    const piId = "33333333-4444-4555-8666-777777777777";
    writeFileSync(
      join(piSessDir, `2026-12-01T09-00-00-000Z_${piId}.jsonl`),
      [
        JSON.stringify({
          type: "session",
          version: 3,
          id: piId,
          timestamp: "2026-12-01T09:00:00.000Z",
          cwd: projDir,
        }),
        JSON.stringify({
          type: "message",
          id: "m1",
          parentId: null,
          timestamp: "2026-12-01T09:00:05.000Z",
          message: {
            role: "user",
            content: [{ type: "text", text: "Migrate auth tokens to Ed25519." }],
            timestamp: 1796115605000,
          },
        }),
        JSON.stringify({
          type: "message",
          id: "m2",
          parentId: "m1",
          timestamp: "2026-12-01T09:00:15.000Z",
          message: {
            role: "assistant",
            model: "gpt-5.4",
            content: [{ type: "text", text: "Switched JWT signer and verifier to EdDSA." }],
            timestamp: 1796115615000,
          },
        }),
      ].join("\n") + "\n",
    );

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "dev-pi" });

    const regPi = new AdapterRegistry().register(new PiAdapter({ homeDir: homePi }));
    const ingest = await ingestLiveSessions(regPi, repo, { all: true });
    expect(ingest.created).toBe(1);
    await repo.commit({ all: true, message: "Capture Pi session for cross-harness restore" });

    const slug = ingest.imported[0]!.session.slug;
    const wbAdapter = new WorkBuddyAdapter({ homeDir: homeTarget });
    const pdAdapter = new PiDesktopAdapter({ homeDir: homeTarget });
    const regTarget = new AdapterRegistry().register(wbAdapter).register(pdAdapter);

    // Cross-restore into WorkBuddy
    const intoWb = await checkoutRefOrSession(regTarget, repo, {
      target: slug,
      cwd: projDir,
      to: "workbuddy",
    });
    expect(intoWb.kind).toBe("session_restored");
    if (intoWb.kind === "session_restored") {
      expect(intoWb.restore.mode).toBe("native");
      const wbExport = await wbAdapter.exportSession(intoWb.restore.conversationId!);
      expect(wbExport.turns).toHaveLength(2);
      expect(wbExport.turns[1]!.content).toContain("EdDSA");
    }

    // Cross-restore into Pi Desktop
    const intoPd = await checkoutRefOrSession(regTarget, repo, {
      target: slug,
      cwd: projDir,
      to: "pi-desktop",
    });
    expect(intoPd.kind).toBe("session_restored");
    if (intoPd.kind === "session_restored") {
      expect(intoPd.restore.mode).toBe("native");
      const pdExport = await pdAdapter.exportSession(intoPd.restore.conversationId!);
      expect(pdExport.turns).toHaveLength(2);
      expect(pdExport.turns[0]!.content).toContain("Ed25519");
    }
  });
});
