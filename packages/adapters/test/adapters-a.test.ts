import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { HumaRepository } from "@huma/core";
import {
  AdapterRegistry,
  AGY_CLI_NATIVE_DB_KEY,
  AGY_CLI_NATIVE_PB_KEY,
  AGY_CLI_NATIVE_SUMMARY_KEY,
  AgyCliAdapter,
  ANTIGRAVITY_NATIVE_DB_KEY,
  AntigravityAdapter,
  checkoutRefOrSession,
  createAgyCliDetector,
  createDefaultAdapterRegistry,
  createKimiDetector,
  createZcodeDetector,
  encodeKimiWorkDirHash,
  encodeZcodeProjectId,
  ingestLiveSessions,
  isValidSqliteBytes,
  KimiAdapter,
  normalizeZcodeSessionId,
  readAntigravitySummaries,
  sanitizeConversationId,
  sanitizeKimiSessionId,
  ZcodeAdapter,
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

describe("Hermetic Bidirectional Harness Adapters — Group A (agy-cli, kimi, zcode)", () => {
  test("AdapterRegistry hermetically detects agy-cli, kimi, and zcode only when present in homeDir", async () => {
    const emptyHome = createTempDir("huma-adapters-a-empty-");
    const regEmpty = createDefaultAdapterRegistry({ homeDir: emptyHome });
    const emptyDetect = await regEmpty.detectAll();
    expect(emptyDetect.configEntries["agy-cli"]?.detected).toBe(false);
    expect(emptyDetect.configEntries.kimi?.detected).toBe(false);
    expect(emptyDetect.configEntries.zcode?.detected).toBe(false);

    const populatedHome = createTempDir("huma-adapters-a-pop-");
    mkdirSync(join(populatedHome, ".gemini", "antigravity-cli", "brain"), { recursive: true });
    mkdirSync(join(populatedHome, ".kimi", "sessions"), { recursive: true });
    mkdirSync(join(populatedHome, ".zcode", "cli", "db"), { recursive: true });
    writeFileSync(join(populatedHome, ".zcode", "cli", "db", "db.sqlite"), "");

    const regPop = createDefaultAdapterRegistry({ homeDir: populatedHome });
    const popDetect = await regPop.detectAll();
    expect(popDetect.configEntries["agy-cli"]?.detected).toBe(true);
    expect(popDetect.configEntries.kimi?.detected).toBe(true);
    expect(popDetect.configEntries.zcode?.detected).toBe(true);
  });

  test("agy-cli: isolates ~/.gemini/antigravity-cli from Desktop antigravity, ingests transcripts + .pb, and restores natively on Machine B", async () => {
    const homeA = createTempDir("huma-agycli-home-a-");
    const homeB = createTempDir("huma-agycli-home-b-");
    const humaHome = createTempDir("huma-agycli-repo-");
    const projDirA = join(createTempDir("huma-agycli-proj-a-"), "edge-router");
    const projDirB = join(createTempDir("huma-agycli-proj-b-"), "edge-router");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    // Seed a Desktop Antigravity session in ~/.gemini/antigravity to verify strict non-duplication
    const desktopConvId = "aaaaaaaa-1111-4111-8111-111111111111";
    const desktopBrainLogs = join(
      homeA,
      ".gemini",
      "antigravity",
      "brain",
      desktopConvId,
      ".system_generated",
      "logs",
    );
    mkdirSync(desktopBrainLogs, { recursive: true });
    writeFileSync(
      join(desktopBrainLogs, "transcript.jsonl"),
      `${JSON.stringify({
        step_index: 0,
        source: "USER_EXPLICIT",
        type: "USER_INPUT",
        status: "DONE",
        created_at: "2026-12-01T09:00:00Z",
        content: "<USER_REQUEST>\nDesktop-only conversation\n</USER_REQUEST>",
      })}\n`,
    );

    // Seed an Antigravity CLI session in ~/.gemini/antigravity-cli
    const cliConvId = "bbbbbbbb-2222-4222-8222-222222222222";
    const internalConvId = "cccccccc-3333-4333-8333-333333333333";
    const agyCliDirA = join(homeA, ".gemini", "antigravity-cli");
    const agyCliDirB = join(homeB, ".gemini", "antigravity-cli");
    mkdirSync(join(agyCliDirA, "conversations"), { recursive: true });
    mkdirSync(join(agyCliDirA, "brain", cliConvId, ".system_generated", "logs"), {
      recursive: true,
    });
    mkdirSync(join(agyCliDirA, "brain", internalConvId, ".system_generated", "logs"), {
      recursive: true,
    });
    mkdirSync(join(agyCliDirA, "cache"), { recursive: true });
    mkdirSync(agyCliDirB, { recursive: true });

    const fakePbBytes = new Uint8Array(320);
    for (let i = 0; i < fakePbBytes.length; i += 1) fakePbBytes[i] = (i * 37 + 11) & 0xff;
    writeFileSync(join(agyCliDirA, "conversations", `${cliConvId}.pb`), fakePbBytes);

    writeFileSync(
      join(agyCliDirA, "brain", cliConvId, ".system_generated", "logs", "transcript.jsonl"),
      [
        JSON.stringify({
          step_index: 0,
          source: "USER_EXPLICIT",
          type: "USER_INPUT",
          status: "DONE",
          created_at: "2026-12-01T10:00:00Z",
          content: "<USER_REQUEST>\nOptimize WebSocket backpressure in edge-router.\n</USER_REQUEST>",
        }),
        JSON.stringify({
          step_index: 1,
          source: "MODEL",
          type: "PLANNER_RESPONSE",
          status: "DONE",
          created_at: "2026-12-01T10:01:00Z",
          model: "gemini-4-neon",
          thinking: "truncated...",
          truncated_fields: ["thinking"],
          content: "Applied high-water mark buffering and drain pause/resume hooks.",
          tool_calls: [
            {
              id: "tc-1",
              name: "edit_file",
              args: { Path: "src/ws.ts" },
            },
          ],
          input_tokens: 1400,
          output_tokens: 260,
          cache_read_tokens: 800,
        }),
      ].join("\n") + "\n",
    );
    writeFileSync(
      join(agyCliDirA, "brain", cliConvId, ".system_generated", "logs", "transcript_full.jsonl"),
      [
        JSON.stringify({ step_index: 0 }),
        JSON.stringify({
          step_index: 1,
          thinking: "Check bufferedAmount against HIGH_WATER_MARK before enqueuing frames.",
        }),
      ].join("\n") + "\n",
    );
    writeFileSync(
      join(agyCliDirA, "brain", cliConvId, "plan.md"),
      "# Backpressure Plan\n- Pause upstream reader above 1 MiB\n",
    );

    // Internal CLI conversation flagged in cache/conversation_metadata.json (should be skipped by default)
    writeFileSync(
      join(agyCliDirA, "brain", internalConvId, ".system_generated", "logs", "transcript.jsonl"),
      `${JSON.stringify({
        step_index: 0,
        source: "USER_EXPLICIT",
        type: "USER_INPUT",
        status: "DONE",
        created_at: "2026-12-01T10:02:00Z",
        content: "internal worker task",
      })}\n`,
    );
    writeFileSync(
      join(agyCliDirA, "cache", "conversation_metadata.json"),
      JSON.stringify({
        conversations: {
          [internalConvId]: {
            is_internal: true,
            last_modified_time: "2026-12-01T10:02:00Z",
          },
        },
      }),
    );

    const dbA = new Database(join(agyCliDirA, "conversation_summaries.db"));
    dbA.exec("PRAGMA journal_mode = WAL;");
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
        cliConvId,
        "WS Backpressure Tuning",
        "Optimize WebSocket backpressure in edge-router.",
        2,
        "2026-12-01 10:01:00+00:00",
        JSON.stringify([pathToFileURL(projDirA).toString()]),
        "CASCADE_RUN_STATUS_IDLE",
        "default-cli-project",
        "",
        0,
      );
    dbA.close();

    // Seed pre-existing summary DB on Machine B to verify automatic DB backup
    const dbBInit = new Database(join(agyCliDirB, "conversation_summaries.db"));
    dbBInit.exec(`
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
    dbBInit.close();

    const agyCliAdapterA = new AgyCliAdapter({ homeDir: homeA });
    const desktopAdapterA = new AntigravityAdapter({ homeDir: homeA });

    // Confirm zero cross-surface session duplication
    const cliListedA = await agyCliAdapterA.listSessions();
    expect(cliListedA.map((s) => s.conversationId)).toEqual([cliConvId]);
    const desktopListedA = await desktopAdapterA.listSessions();
    expect(desktopListedA.map((s) => s.conversationId)).toEqual([desktopConvId]);

    // Ingest on Machine A into Huma repository (with small blob threshold to exercise Blob Pointer)
    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    const regA = new AdapterRegistry().register(agyCliAdapterA);
    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    expect(ingest.created).toBe(1);
    expect(ingest.totalTurnsAdded).toBe(2);
    await repo.commit({ all: true, message: "Capture agy-cli session" });

    const slug = ingest.imported[0]!.session.slug;
    const fp = ingest.imported[0]!.projectFingerprint;
    const snap = await repo.getSessionAtRef("HEAD", fp, slug);
    expect(snap?.artifacts.some((a) => a.relativeName === AGY_CLI_NATIVE_PB_KEY)).toBe(true);

    // Restore natively on Machine B into remapped project path
    const agyCliAdapterB = new AgyCliAdapter({ homeDir: homeB });
    const regB = new AdapterRegistry().register(agyCliAdapterB);
    const restored = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "agy-cli",
    });

    expect(restored.kind).toBe("session_restored");
    if (restored.kind !== "session_restored") throw new Error("unexpected");
    expect(restored.restore.mode).toBe("native");
    expect(restored.restore.conversationId).toBe(cliConvId);
    expect(restored.restore.backupPath).toBeTruthy();
    expect(existsSync(restored.restore.backupPath!)).toBe(true);
    expect(restored.restore.launchCommand).toContain(`agy --resume ${cliConvId}`);

    // Verify .pb bytes, user artifact, summaries DB, and last_conversations.json cache on Machine B
    expect(
      new Uint8Array(readFileSync(join(agyCliDirB, "conversations", `${cliConvId}.pb`))),
    ).toEqual(fakePbBytes);
    expect(readFileSync(join(agyCliDirB, "brain", cliConvId, "plan.md"), "utf-8")).toContain(
      "Backpressure Plan",
    );
    const lastConvsB = JSON.parse(
      readFileSync(join(agyCliDirB, "cache", "last_conversations.json"), "utf-8"),
    ) as Record<string, string>;
    expect(lastConvsB[projDirB]).toBe(cliConvId);

    const summariesB = readAntigravitySummaries(agyCliDirB);
    expect(summariesB).toHaveLength(1);
    expect(summariesB[0]!.workspacePaths).toEqual([projDirB]);

    // Round-trip re-export on Machine B
    const listedB = await agyCliAdapterB.listConversations({ projectPath: projDirB });
    expect(listedB).toHaveLength(1);
    const exportedB = await agyCliAdapterB.exportSession(cliConvId);
    expect(exportedB.meta.sourceHarness).toBe("agy-cli");
    expect(exportedB.turns).toHaveLength(2);
    expect(exportedB.turns[1]!.thinking).toContain("HIGH_WATER_MARK");
    expect(exportedB.turns[1]!.toolCalls?.[0]?.name).toBe("edit_file");

    // Collision guard when .pb differs without --force
    writeFileSync(join(agyCliDirB, "conversations", `${cliConvId}.pb`), new Uint8Array([9, 9, 9]));
    await expect(
      checkoutRefOrSession(regB, repo, { target: slug, cwd: projDirB, to: "agy-cli" }),
    ).rejects.toThrow(/--force/);

    await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "agy-cli",
      force: true,
    });
    expect(
      new Uint8Array(readFileSync(join(agyCliDirB, "conversations", `${cliConvId}.pb`))),
    ).toEqual(fakePbBytes);

    // Handoff mode produces agy -i launch command
    const handoffRes = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "agy-cli",
      mode: "handoff",
    });
    expect(handoffRes.kind).toBe("session_restored");
    if (handoffRes.kind === "session_restored") {
      expect(handoffRes.restore.mode).toBe("handoff");
      expect(handoffRes.restore.launchCommand).toContain("agy -i");
      expect(existsSync(handoffRes.restore.handoffBundle.handoffPath)).toBe(true);
    }
  });

  test("kimi: ingests ~/.kimi (kimi.json + context.jsonl + wire.jsonl + state.json) and restores native resumable session on Machine B", async () => {
    const homeA = createTempDir("huma-kimi-home-a-");
    const homeB = createTempDir("huma-kimi-home-b-");
    const humaHome = createTempDir("huma-kimi-repo-");
    const projDirA = join(createTempDir("huma-kimi-proj-a-"), "kv-engine");
    const projDirB = join(createTempDir("huma-kimi-proj-b-"), "kv-engine");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const sessionId = "550e8400-e29b-41d4-a716-446655440099";
    const workDirHashA = encodeKimiWorkDirHash(projDirA);
    const sessionDirA = join(homeA, ".kimi", "sessions", workDirHashA, sessionId);
    mkdirSync(sessionDirA, { recursive: true });

    writeFileSync(
      join(homeA, ".kimi", "kimi.json"),
      JSON.stringify(
        {
          work_dirs: [
            {
              path: projDirA,
              kaos: "local",
              last_session_id: sessionId,
            },
          ],
        },
        null,
        2,
      ),
    );

    writeFileSync(
      join(sessionDirA, "state.json"),
      JSON.stringify({
        version: 1,
        custom_title: "Implement LSM Compaction Scheduler",
        title_generated: true,
        wire_mtime: 1764583260.5,
        archived: false,
      }),
    );

    writeFileSync(
      join(sessionDirA, "context.jsonl"),
      [
        JSON.stringify({ role: "_system_prompt", content: "You are Kimi Code CLI." }),
        JSON.stringify({ role: "_checkpoint", id: 0 }),
        JSON.stringify({
          role: "user",
          content: [{ type: "text", text: "<system>CHECKPOINT 0</system>" }],
        }),
        JSON.stringify({
          role: "user",
          content: "Add leveled compaction scheduling with tombstones.",
        }),
        JSON.stringify({
          role: "assistant",
          content: [
            { type: "think", think: "Inspect memtable flush triggers and L0 overlap count." },
            { type: "text", text: "Let me inspect the SSTable manifest first." },
          ],
          tool_calls: [
            {
              type: "function",
              id: "call_kimi_01",
              function: {
                name: "Shell",
                arguments: JSON.stringify({ command: "ls -la src/lsm" }),
              },
            },
          ],
        }),
        JSON.stringify({
          role: "tool",
          tool_call_id: "call_kimi_01",
          content: "manifest.rs\ncompactor.rs\n",
        }),
        JSON.stringify({
          role: "assistant",
          content: "Implemented L0->L1 leveled compaction picker with tombstone GC.",
        }),
        JSON.stringify({ role: "_usage", token_count: 6840 }),
      ].join("\n") + "\n",
    );

    writeFileSync(
      join(sessionDirA, "wire.jsonl"),
      [
        JSON.stringify({ type: "metadata", protocol_version: "1.3" }),
        JSON.stringify({
          timestamp: 1764583200.25,
          message: {
            type: "TurnBegin",
            payload: { user_input: "Add leveled compaction scheduling with tombstones." },
          },
        }),
        JSON.stringify({
          timestamp: 1764583210.5,
          message: {
            type: "StatusUpdate",
            payload: {
              model: "kimi-k2.5-coding",
              token_usage: { input_other: 4000, input_cache_read: 2000, output: 840 },
            },
          },
        }),
        JSON.stringify({
          timestamp: 1764583260.5,
          message: { type: "TurnEnd", payload: {} },
        }),
      ].join("\n") + "\n",
    );

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a" });

    const adapterA = new KimiAdapter({ homeDir: homeA });
    const regA = new AdapterRegistry().register(adapterA);
    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    expect(ingest.created).toBe(1);
    expect(ingest.totalTurnsAdded).toBe(3);
    await repo.commit({ all: true, message: "Capture Kimi CLI session" });

    // Restore natively onto Machine B at projDirB
    const adapterB = new KimiAdapter({ homeDir: homeB });
    const regB = new AdapterRegistry().register(adapterB);
    const slug = ingest.imported[0]!.session.slug;

    const restored = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "kimi",
    });
    expect(restored.kind).toBe("session_restored");
    if (restored.kind !== "session_restored") throw new Error("unexpected");

    const expectedHashB = encodeKimiWorkDirHash(projDirB);
    const expectedContextB = join(
      homeB,
      ".kimi",
      "sessions",
      expectedHashB,
      sessionId,
      "context.jsonl",
    );
    expect(restored.restore.mode).toBe("native");
    expect(restored.restore.conversationId).toBe(sessionId);
    expect(restored.restore.nativePath).toBe(expectedContextB);
    expect(existsSync(expectedContextB)).toBe(true);
    expect(restored.restore.launchCommand).toContain(`kimi --work-dir`);
    expect(restored.restore.launchCommand).toContain(`--session ${sessionId}`);

    // Verify Machine B's kimi.json maps projDirB -> sessionId
    const kimiJsonB = JSON.parse(
      readFileSync(join(homeB, ".kimi", "kimi.json"), "utf-8"),
    ) as { work_dirs: Array<{ path: string; kaos: string; last_session_id: string }> };
    expect(kimiJsonB.work_dirs).toEqual([
      {
        path: projDirB,
        kaos: "local",
        last_session_id: sessionId,
      },
    ]);

    // Verify restored context.jsonl contains paired role:"tool" response after assistant tool_calls
    const restoredContextLines = readFileSync(expectedContextB, "utf-8")
      .trim()
      .split("\n")
      .map((l) => JSON.parse(l) as { role: string; tool_call_id?: string; content?: unknown });
    const toolResponseLine = restoredContextLines.find(
      (l) => l.role === "tool" && l.tool_call_id === "call_kimi_01",
    );
    expect(toolResponseLine).toBeTruthy();
    expect(String(toolResponseLine?.content)).toContain("manifest.rs");

    // Round-trip re-export on Machine B preserves title, thinking, tool call args + output, model, and usage
    const listedB = await adapterB.listSessions({ projectPath: projDirB });
    expect(listedB).toHaveLength(1);
    expect(listedB[0]!.title).toBe("Implement LSM Compaction Scheduler");

    const exportedB = await adapterB.exportSession(sessionId);
    expect(exportedB.turns).toHaveLength(3);
    expect(exportedB.turns[0]!.content).toContain("leveled compaction");
    expect(exportedB.turns[1]!.thinking).toContain("L0 overlap count");
    expect(exportedB.turns[1]!.toolCalls).toHaveLength(1);
    expect(exportedB.turns[1]!.toolCalls![0]!.name).toBe("Shell");
    expect(exportedB.turns[1]!.toolCalls![0]!.arguments).toEqual({ command: "ls -la src/lsm" });
    expect(String(exportedB.turns[1]!.toolCalls![0]!.output)).toContain("compactor.rs");
    expect(exportedB.turns[2]!.usage?.totalTokens).toBe(6840);
    expect(exportedB.meta.metadata?.modelsUsed).toEqual(["kimi-k2.5-coding"]);

    // Collision guard without --force, succeeds with --force
    await expect(
      checkoutRefOrSession(regB, repo, { target: slug, cwd: projDirB, to: "kimi" }),
    ).rejects.toThrow(/--force/);

    const forced = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "kimi",
      force: true,
    });
    expect(forced.kind).toBe("session_restored");

    // Handoff fallback verification
    const handoff = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "kimi",
      mode: "handoff",
    });
    expect(handoff.kind).toBe("session_restored");
    if (handoff.kind === "session_restored") {
      expect(handoff.restore.mode).toBe("handoff");
      expect(handoff.restore.launchCommand).toContain("kimi --work-dir");
      expect(existsSync(handoff.restore.handoffBundle.handoffPath)).toBe(true);
    }
  });

  test("zcode: ingests ~/.zcode/cli/db/db.sqlite (session + message + part) and restores native SQLite + v2 task index on Machine B", async () => {
    const homeA = createTempDir("huma-zcode-home-a-");
    const homeB = createTempDir("huma-zcode-home-b-");
    const humaHome = createTempDir("huma-zcode-repo-");
    const projDirA = join(createTempDir("huma-zcode-proj-a-"), "auth-service");
    const projDirB = join(createTempDir("huma-zcode-proj-b-"), "auth-service");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const sessionId = "sess_74ff8c6a-52fe-4ae6-93f8-a3ea28e3a4e4";
    const sideChatId = "sess_99999999-52fe-4ae6-93f8-a3ea28e3a4e4";
    const cliDbDirA = join(homeA, ".zcode", "cli", "db");
    mkdirSync(cliDbDirA, { recursive: true });

    const dbA = new Database(join(cliDbDirA, "db.sqlite"));
    dbA.exec("PRAGMA journal_mode = WAL;");
    dbA.exec(`
      CREATE TABLE session (
        id text primary key,
        project_id text not null,
        workspace_id text,
        parent_id text,
        slug text not null,
        directory text not null,
        path text,
        title text not null,
        version text not null,
        permission text,
        time_created integer not null,
        time_updated integer not null,
        time_archived integer,
        task_type text not null default 'interactive',
        title_source text not null default 'first_input',
        trace_id text
      );
      CREATE TABLE message (
        id text primary key,
        session_id text not null references session(id) on delete cascade,
        time_created integer not null,
        time_updated integer not null,
        data text not null,
        sequence integer
      );
      CREATE TABLE part (
        id text primary key,
        message_id text not null references message(id) on delete cascade,
        session_id text not null,
        time_created integer not null,
        time_updated integer not null,
        data text not null,
        sequence integer
      );
    `);

    const t0 = 1764586800000;
    const t1 = 1764586815000;
    dbA
      .query(
        `INSERT INTO session (
          id, project_id, parent_id, slug, directory, path, title, version,
          time_created, time_updated, task_type
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        sessionId,
        encodeZcodeProjectId(projDirA),
        null,
        sessionId,
        projDirA,
        projDirA,
        "Passkey WebAuthn Verification",
        "0.16.9",
        t0,
        t1,
        "interactive",
      );

    // Side-chat child session (should be excluded by default unless includeSubagents=true)
    dbA
      .query(
        `INSERT INTO session (
          id, project_id, parent_id, slug, directory, path, title, version,
          time_created, time_updated, task_type
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        sideChatId,
        encodeZcodeProjectId(projDirA),
        sessionId,
        sideChatId,
        projDirA,
        projDirA,
        "Side chat",
        "0.16.9",
        t0,
        t1,
        "selection_side_chat",
      );

    // User message + text part
    dbA
      .query(
        `INSERT INTO message (id, session_id, time_created, time_updated, data, sequence)
         VALUES (?, ?, ?, ?, ?, ?)`,
      )
      .run(
        "msg_u1",
        sessionId,
        t0,
        t0,
        JSON.stringify({
          role: "user",
          time: { created: t0 },
          agent: "zcode-agent",
          contextSnapshot: { envInfo: { cwd: projDirA } },
        }),
        0,
      );
    dbA
      .query(
        `INSERT INTO part (id, message_id, session_id, time_created, time_updated, data, sequence)
         VALUES (?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        "part_u1_text",
        "msg_u1",
        sessionId,
        t0,
        t0,
        JSON.stringify({
          type: "text",
          text: "Verify WebAuthn RP ID hash and counter replay protection.",
          time: { start: t0, end: t0 },
        }),
        0,
      );

    // Cancelled empty stub assistant message (like real ZCode retries) — should be skipped cleanly
    dbA
      .query(
        `INSERT INTO message (id, session_id, time_created, time_updated, data, sequence)
         VALUES (?, ?, ?, ?, ?, ?)`,
      )
      .run(
        "msg_a_cancelled",
        sessionId,
        t0 + 100,
        t0 + 200,
        JSON.stringify({
          role: "assistant",
          time: { created: t0 + 100, completed: t0 + 200 },
          error: {
            name: "AiSdkModelAdapterError",
            data: { message: "Cancelled", attribution: { reason: "cancelled" } },
          },
        }),
        1,
      );

    // Completed assistant message with reasoning + tool + text + tokens
    dbA
      .query(
        `INSERT INTO message (id, session_id, time_created, time_updated, data, sequence)
         VALUES (?, ?, ?, ?, ?, ?)`,
      )
      .run(
        "msg_a1",
        sessionId,
        t1,
        t1,
        JSON.stringify({
          role: "assistant",
          time: { created: t1, completed: t1 },
          parentID: "msg_u1",
          modelId: "glm-5-coding",
          providerId: "zhipu",
          agent: "zcode-agent",
          path: { cwd: projDirA, root: projDirA },
          tokens: {
            total: 12400,
            input: 11900,
            output: 500,
            reasoning: 140,
            cache: { read: 8000, write: 0 },
          },
          finish: "stop",
        }),
        2,
      );

    dbA
      .query(
        `INSERT INTO part (id, message_id, session_id, time_created, time_updated, data, sequence)
         VALUES (?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        "part_a1_reasoning",
        "msg_a1",
        sessionId,
        t1,
        t1,
        JSON.stringify({
          type: "reasoning",
          text: "RP ID hash must equal SHA-256(rpId) and signCount must strictly increase when > 0.",
        }),
        0,
      );
    dbA
      .query(
        `INSERT INTO part (id, message_id, session_id, time_created, time_updated, data, sequence)
         VALUES (?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        "part_a1_tool",
        "msg_a1",
        sessionId,
        t1,
        t1,
        JSON.stringify({
          type: "tool",
          callID: "call_zcode_99",
          declarationIndex: 0,
          tool: "Bash",
          state: {
            status: "completed",
            input: { command: "bun test src/webauthn.test.ts" },
            output: "4 pass, 0 fail",
            title: "Bash",
          },
        }),
        1,
      );
    dbA
      .query(
        `INSERT INTO part (id, message_id, session_id, time_created, time_updated, data, sequence)
         VALUES (?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        "part_a1_text",
        "msg_a1",
        sessionId,
        t1,
        t1,
        JSON.stringify({
          type: "text",
          text: "Added SHA-256 RP ID verification and monotonic signCount enforcement.",
        }),
        2,
      );
    dbA.close();

    // Pre-create Machine B's cli/db/db.sqlite and v2/ directory to verify backup + v2 tasks index sync
    mkdirSync(join(homeB, ".zcode", "cli", "db"), { recursive: true });
    mkdirSync(join(homeB, ".zcode", "v2"), { recursive: true });
    const dbBInit = new Database(join(homeB, ".zcode", "cli", "db", "db.sqlite"));
    dbBInit.exec("CREATE TABLE IF NOT EXISTS local_setting (k text primary key);");
    dbBInit.close();

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a" });

    const adapterA = new ZcodeAdapter({ homeDir: homeA });
    const regA = new AdapterRegistry().register(adapterA);
    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    expect(ingest.created).toBe(1);
    expect(ingest.totalTurnsAdded).toBe(2);
    await repo.commit({ all: true, message: "Capture ZCode session" });

    // Restore natively on Machine B
    const adapterB = new ZcodeAdapter({ homeDir: homeB });
    const regB = new AdapterRegistry().register(adapterB);
    const slug = ingest.imported[0]!.session.slug;

    const restored = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "zcode",
    });
    expect(restored.kind).toBe("session_restored");
    if (restored.kind !== "session_restored") throw new Error("unexpected");

    expect(restored.restore.mode).toBe("native");
    expect(restored.restore.conversationId).toBe(sessionId);
    expect(restored.restore.nativePath).toBe(join(homeB, ".zcode", "cli", "db", "db.sqlite"));
    expect(restored.restore.backupPath).toBeTruthy();
    expect(existsSync(restored.restore.backupPath!)).toBe(true);
    expect(restored.restore.launchCommand).toContain(`zcode --resume ${sessionId}`);

    // Verify v2/tasks-index.sqlite was also populated for ZCode Desktop UI
    const v2DbB = new Database(join(homeB, ".zcode", "v2", "tasks-index.sqlite"), {
      readonly: true,
    });
    const taskRow = v2DbB
      .query<{ task_id: string; workspace_path: string; title: string }, [string]>(
        "SELECT task_id, workspace_path, title FROM tasks WHERE task_id = ?",
      )
      .get(sessionId);
    v2DbB.close();
    expect(taskRow).toEqual({
      task_id: sessionId,
      workspace_path: projDirB,
      title: "Passkey WebAuthn Verification",
    });

    // Round-trip re-export on Machine B
    const listedB = await adapterB.listSessions({ projectPath: projDirB });
    expect(listedB).toHaveLength(1);
    expect(listedB[0]!.conversationId).toBe(sessionId);
    expect(listedB[0]!.harnessProjectId).toBe(encodeZcodeProjectId(projDirB));

    const exportedB = await adapterB.exportSession(sessionId);
    expect(exportedB.turns).toHaveLength(2);
    expect(exportedB.turns[1]!.model).toBe("glm-5-coding");
    expect(exportedB.turns[1]!.thinking).toContain("SHA-256(rpId)");
    expect(exportedB.turns[1]!.toolCalls).toHaveLength(1);
    expect(exportedB.turns[1]!.toolCalls![0]!.name).toBe("Bash");
    expect(exportedB.turns[1]!.toolCalls![0]!.output).toBe("4 pass, 0 fail");
    expect(exportedB.turns[1]!.usage?.inputTokens).toBe(11900);
    expect(exportedB.turns[1]!.usage?.cacheReadTokens).toBe(8000);

    // Collision guard without --force, succeeds with --force
    await expect(
      checkoutRefOrSession(regB, repo, { target: slug, cwd: projDirB, to: "zcode" }),
    ).rejects.toThrow(/--force/);

    const forced = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "zcode",
      force: true,
    });
    expect(forced.kind).toBe("session_restored");

    // Handoff mode verification
    const handoff = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "zcode",
      mode: "handoff",
    });
    expect(handoff.kind).toBe("session_restored");
    if (handoff.kind === "session_restored") {
      expect(handoff.restore.mode).toBe("handoff");
      expect(handoff.restore.launchCommand).toContain("zcode -p");
      expect(existsSync(handoff.restore.handoffBundle.handoffPath)).toBe(true);
    }
  });

  test("Cross-harness native migration: Kimi session restores cleanly into ZCode and agy-cli", async () => {
    const homeSource = createTempDir("huma-cross-src-");
    const homeTarget = createTempDir("huma-cross-dst-");
    const humaHome = createTempDir("huma-cross-repo-");
    const projSrc = join(createTempDir("huma-cross-proj-a-"), "shared-svc");
    const projDst = join(createTempDir("huma-cross-proj-b-"), "shared-svc");
    mkdirSync(projSrc, { recursive: true });
    mkdirSync(projDst, { recursive: true });

    const kimiSessionId = "77777777-8888-4999-aaaa-bbbbbbbbbbbb";
    const kimiSessDir = join(
      homeSource,
      ".kimi",
      "sessions",
      encodeKimiWorkDirHash(projSrc),
      kimiSessionId,
    );
    mkdirSync(kimiSessDir, { recursive: true });
    writeFileSync(
      join(homeSource, ".kimi", "kimi.json"),
      JSON.stringify({ work_dirs: [{ path: projSrc, kaos: "local", last_session_id: kimiSessionId }] }),
    );
    writeFileSync(
      join(kimiSessDir, "context.jsonl"),
      [
        JSON.stringify({ role: "user", content: "Migrate distributed lock from Redis to Raft." }),
        JSON.stringify({
          role: "assistant",
          content: [
            { type: "think", think: "Fencing tokens prevent split-brain writes." },
            { type: "text", text: "Introduced monotonic lease fencing tokens." },
          ],
        }),
      ].join("\n") + "\n",
    );

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-src" });
    const regSrc = createDefaultAdapterRegistry({ homeDir: homeSource });
    const ingest = await ingestLiveSessions(regSrc, repo, { all: true, harness: "kimi" });
    expect(ingest.created).toBe(1);
    await repo.commit({ all: true, message: "Capture Kimi session for cross-harness restore" });

    const slug = ingest.imported[0]!.session.slug;
    const regDst = createDefaultAdapterRegistry({ homeDir: homeTarget });

    // 1. Cross-restore Kimi -> ZCode natively
    const toZcode = await checkoutRefOrSession(regDst, repo, {
      target: slug,
      cwd: projDst,
      to: "zcode",
    });
    expect(toZcode.kind).toBe("session_restored");
    if (toZcode.kind !== "session_restored") throw new Error("unexpected");
    expect(toZcode.restore.mode).toBe("native");
    expect(toZcode.restore.conversationId).toMatch(/^sess_/);

    const zcodeDst = new ZcodeAdapter({ homeDir: homeTarget });
    const zcodeExported = await zcodeDst.exportSession(toZcode.restore.conversationId!);
    expect(zcodeExported.turns).toHaveLength(2);
    expect(zcodeExported.turns[1]!.thinking).toContain("Fencing tokens");

    // 2. Cross-restore Kimi -> agy-cli natively (synthesizes transcript.jsonl + summary DB, launches with agy -i)
    const toAgyCli = await checkoutRefOrSession(regDst, repo, {
      target: slug,
      cwd: projDst,
      to: "agy-cli",
    });
    expect(toAgyCli.kind).toBe("session_restored");
    if (toAgyCli.kind !== "session_restored") throw new Error("unexpected");
    expect(toAgyCli.restore.mode).toBe("native");
    expect(toAgyCli.restore.launchCommand).toContain("agy -i");

    const agyCliDst = new AgyCliAdapter({ homeDir: homeTarget });
    const agyExported = await agyCliDst.exportSession(toAgyCli.restore.conversationId!);
    expect(agyExported.turns).toHaveLength(2);
    expect(agyExported.turns[0]!.content).toContain("Migrate distributed lock");
  });

  test("Security hardening: rejects or replaces shell-metacharacter session IDs and supports detector-only generic launch hints", async () => {
    const unsafePayloads = [
      "foo;touch_pwn",
      "foo$(id)",
      "`whoami`",
      "foo bar",
      ".",
      "..",
      "a..b",
      "--dangerously-skip-permissions",
      "../escape",
    ];

    for (const payload of unsafePayloads) {
      expect(() => sanitizeConversationId(payload)).toThrow(/Invalid/);
      expect(() => sanitizeKimiSessionId(payload)).toThrow(/Invalid/);
      const normalizedZcode = normalizeZcodeSessionId(`sess_${payload}`);
      expect(normalizedZcode).toMatch(
        /^sess_[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/,
      );
    }

    const homeTarget = createTempDir("huma-sec-home-");
    const humaHome = createTempDir("huma-sec-repo-");
    const projDir = join(createTempDir("huma-sec-proj-"), "sec-app");
    mkdirSync(projDir, { recursive: true });

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-sec" });

    // Import crafted sessions with shell metacharacters in sourceConversationId / summary.json
    const agyImp = await repo.importSession({
      cwd: projDir,
      title: "Crafted Agy CLI Session",
      sourceHarness: "agy-cli",
      sourceConversationId: "foo;touch_pwn",
      turns: [
        {
          sequence: 1,
          role: "user",
          type: "message",
          sourceHarness: "agy-cli",
          createdAt: "2026-12-01T12:00:00Z",
          content: "Test safe ID replacement",
        },
      ],
      artifacts: [
        {
          relativeName: AGY_CLI_NATIVE_PB_KEY,
          content: new Uint8Array([1, 2, 3, 4]),
        },
        {
          relativeName: AGY_CLI_NATIVE_SUMMARY_KEY,
          content: new TextEncoder().encode(JSON.stringify({ conversationId: "bar$(id)" })),
        },
      ],
    });

    const kimiImp = await repo.importSession({
      cwd: projDir,
      title: "Crafted Kimi Session",
      sourceHarness: "kimi",
      sourceConversationId: "foo;touch_pwn",
      turns: [
        {
          sequence: 1,
          role: "user",
          type: "message",
          sourceHarness: "kimi",
          createdAt: "2026-12-01T12:00:00Z",
          content: "Test Kimi safe ID",
        },
      ],
    });

    const zcodeImp = await repo.importSession({
      cwd: projDir,
      title: "Crafted ZCode Session",
      sourceHarness: "zcode",
      sourceConversationId: "sess_foo$(id)",
      turns: [
        {
          sequence: 1,
          role: "user",
          type: "message",
          sourceHarness: "zcode",
          createdAt: "2026-12-01T12:00:00Z",
          content: "Test ZCode safe ID",
        },
      ],
    });
    await repo.commit({ all: true, message: "Commit crafted sessions" });

    const regFull = createDefaultAdapterRegistry({ homeDir: homeTarget });

    const resAgy = await checkoutRefOrSession(regFull, repo, {
      target: agyImp.session.slug,
      cwd: projDir,
      to: "agy-cli",
    });
    if (resAgy.kind !== "session_restored") throw new Error("unexpected");
    expect(resAgy.restore.conversationId).toMatch(
      /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/,
    );
    expect(resAgy.restore.launchCommand).not.toContain("touch_pwn");
    expect(resAgy.restore.launchCommand).not.toContain("$(id)");

    const resKimi = await checkoutRefOrSession(regFull, repo, {
      target: kimiImp.session.slug,
      cwd: projDir,
      to: "kimi",
    });
    if (resKimi.kind !== "session_restored") throw new Error("unexpected");
    expect(resKimi.restore.conversationId).toMatch(
      /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/,
    );
    expect(resKimi.restore.launchCommand).not.toContain("touch_pwn");

    const resZcode = await checkoutRefOrSession(regFull, repo, {
      target: zcodeImp.session.slug,
      cwd: projDir,
      to: "zcode",
    });
    if (resZcode.kind !== "session_restored") throw new Error("unexpected");
    expect(resZcode.restore.conversationId).toMatch(
      /^sess_[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/,
    );
    expect(resZcode.restore.launchCommand).not.toContain("$(id)");

    // Verify detector-only generic launch hints in sync.ts
    const detectorOnlyReg = new AdapterRegistry()
      .register(createAgyCliDetector({ homeDir: homeTarget }))
      .register(createKimiDetector({ homeDir: homeTarget }))
      .register(createZcodeDetector({ homeDir: homeTarget }));

    const genAgy = await checkoutRefOrSession(detectorOnlyReg, repo, {
      target: agyImp.session.slug,
      cwd: projDir,
      to: "agy-cli",
    });
    if (genAgy.kind !== "session_restored") throw new Error("unexpected");
    expect(genAgy.restore.launchCommand).toContain("agy -i");

    const genKimi = await checkoutRefOrSession(detectorOnlyReg, repo, {
      target: kimiImp.session.slug,
      cwd: projDir,
      to: "kimi",
    });
    if (genKimi.kind !== "session_restored") throw new Error("unexpected");
    expect(genKimi.restore.launchCommand).toContain("kimi --work-dir");

    const genZcode = await checkoutRefOrSession(detectorOnlyReg, repo, {
      target: zcodeImp.session.slug,
      cwd: projDir,
      to: "zcode",
    });
    if (genZcode.kind !== "session_restored") throw new Error("unexpected");
    expect(genZcode.restore.launchCommand).toContain("zcode -p");
  });

  test("agy-cli (.db WAL) & Cross-Surface Portability: captures WAL .db, cleans stale -wal/-shm, and cross-restores .db bidirectionally between agy-cli and antigravity", async () => {
    const homeA = createTempDir("huma-agycli-wal-a-");
    const homeB = createTempDir("huma-agycli-wal-b-");
    const humaHome = createTempDir("huma-agycli-wal-repo-");
    const projDirA = join(createTempDir("huma-agycli-wal-proj-a-"), "mesh-proxy");
    const projDirB = join(createTempDir("huma-agycli-wal-proj-b-"), "mesh-proxy");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const cliConvId = "dddddddd-4444-4444-8444-444444444444";
    const deskConvId = "eeeeeeee-5555-4555-8555-555555555555";
    const agyCliDirA = join(homeA, ".gemini", "antigravity-cli");
    const agyDeskDirA = join(homeA, ".gemini", "antigravity");
    const agyCliDirB = join(homeB, ".gemini", "antigravity-cli");
    const agyDeskDirB = join(homeB, ".gemini", "antigravity");

    mkdirSync(join(agyCliDirA, "conversations"), { recursive: true });
    mkdirSync(join(agyCliDirA, "brain", cliConvId, ".system_generated", "logs"), {
      recursive: true,
    });
    mkdirSync(join(agyDeskDirA, "conversations"), { recursive: true });
    mkdirSync(join(agyDeskDirA, "brain", deskConvId, ".system_generated", "logs"), {
      recursive: true,
    });
    mkdirSync(agyCliDirB, { recursive: true });
    mkdirSync(agyDeskDirB, { recursive: true });

    const createWalConvDb = (dbFile: string, tag: string): Database => {
      const db = new Database(dbFile);
      db.exec("PRAGMA journal_mode = WAL;");
      db.exec("PRAGMA wal_autocheckpoint = 0;");
      db.exec("CREATE TABLE steps (idx integer PRIMARY KEY, label text NOT NULL);");
      db.query("INSERT INTO steps (idx, label) VALUES (0, ?)").run(`${tag}-base`);
      db.exec("PRAGMA wal_checkpoint(TRUNCATE);");
      db.query("INSERT INTO steps (idx, label) VALUES (1, ?)").run(`${tag}-wal-only`);
      return db;
    };

    const cliWriter = createWalConvDb(join(agyCliDirA, "conversations", `${cliConvId}.db`), "cli");
    const deskWriter = createWalConvDb(
      join(agyDeskDirA, "conversations", `${deskConvId}.db`),
      "desktop",
    );
    expect(statSync(join(agyCliDirA, "conversations", `${cliConvId}.db-wal`)).size).toBeGreaterThan(0);
    expect(statSync(join(agyDeskDirA, "conversations", `${deskConvId}.db-wal`)).size).toBeGreaterThan(0);

    const seedSummariesAndTranscript = (baseDir: string, convId: string, title: string, prompt: string) => {
      writeFileSync(
        join(baseDir, "brain", convId, ".system_generated", "logs", "transcript.jsonl"),
        [
          JSON.stringify({
            step_index: 0,
            source: "USER_EXPLICIT",
            type: "USER_INPUT",
            status: "DONE",
            created_at: "2026-12-01T15:00:00Z",
            content: `<USER_REQUEST>\n${prompt}\n</USER_REQUEST>`,
          }),
          JSON.stringify({
            step_index: 1,
            source: "MODEL",
            type: "PLANNER_RESPONSE",
            status: "DONE",
            created_at: "2026-12-01T15:01:00Z",
            model: "gemini-4-neon",
            content: `Completed ${title}.`,
          }),
        ].join("\n") + "\n",
      );
      writeFileSync(join(baseDir, "brain", convId, "spec.md"), `# ${title}\n`);
      const db = new Database(join(baseDir, "conversation_summaries.db"));
      db.exec(`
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
          nesting_depth integer NOT NULL DEFAULT 0,
          last_user_input_time datetime NOT NULL
        );
      `);
      db.query(
        `INSERT INTO conversation_summaries VALUES (?, ?, ?, 2, '2026-12-01 15:01:00+00:00', ?, 'CASCADE_RUN_STATUS_IDLE', 'proj-1', '', 0, '2026-12-01 15:00:00+00:00')`,
      ).run(convId, title, prompt, JSON.stringify([pathToFileURL(projDirA).toString()]));
      db.close();
    };

    seedSummariesAndTranscript(agyCliDirA, cliConvId, "CLI WAL Session", "Tune mesh proxy keepalive");
    seedSummariesAndTranscript(
      agyDeskDirA,
      deskConvId,
      "Desktop WAL Session",
      "Trace desktop cascade graph",
    );

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    const regA = new AdapterRegistry()
      .register(new AgyCliAdapter({ homeDir: homeA }))
      .register(new AntigravityAdapter({ homeDir: homeA }));

    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    cliWriter.close();
    deskWriter.close();
    expect(ingest.created).toBe(2);
    await repo.commit({ all: true, message: "Capture agy-cli & desktop WAL DB mirrors" });

    const cliImp = ingest.imported.find((i) => i.session.sourceHarness === "agy-cli")!;
    const deskImp = ingest.imported.find((i) => i.session.sourceHarness === "antigravity")!;

    const cliSnap = await repo.getSessionAtRef("HEAD", cliImp.projectFingerprint, cliImp.session.slug);
    const deskSnap = await repo.getSessionAtRef("HEAD", deskImp.projectFingerprint, deskImp.session.slug);
    expect(
      isValidSqliteBytes(
        cliSnap!.artifacts.find((a) => a.relativeName === AGY_CLI_NATIVE_DB_KEY)!.content!,
      ),
    ).toBe(true);
    expect(
      isValidSqliteBytes(
        deskSnap!.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_DB_KEY)!.content!,
      ),
    ).toBe(true);

    const regB = new AdapterRegistry()
      .register(new AgyCliAdapter({ homeDir: homeB }))
      .register(new AntigravityAdapter({ homeDir: homeB }));

    // 1. agy-cli -> agy-cli native .db restore + stale -wal/-shm cleanup + --force backup
    const cliRestored = await checkoutRefOrSession(regB, repo, {
      target: cliImp.session.slug,
      cwd: projDirB,
      to: "agy-cli",
    });
    expect(cliRestored.kind).toBe("session_restored");
    if (cliRestored.kind !== "session_restored") throw new Error("unexpected");
    const dstCliDb = join(agyCliDirB, "conversations", `${cliConvId}.db`);
    expect(cliRestored.restore.nativePath).toBe(dstCliDb);
    expect(cliRestored.restore.launchCommand).toContain(`agy --resume ${cliConvId}`);

    const checkSteps = (dbFile: string) => {
      const db = new Database(dbFile, { readonly: true });
      try {
        return db
          .query<{ label: string }, []>("SELECT label FROM steps ORDER BY idx ASC")
          .all()
          .map((r) => r.label);
      } finally {
        db.close();
      }
    };
    expect(checkSteps(dstCliDb)).toEqual(["cli-base", "cli-wal-only"]);

    // Plant stale diverged -wal/-shm on Machine B agy-cli DB
    const staleTmp = createTempDir("huma-agycli-stale-");
    const staleFile = join(staleTmp, "stale.db");
    copyFileSync(dstCliDb, staleFile);
    const sw = new Database(staleFile);
    sw.exec("PRAGMA journal_mode = WAL;");
    sw.exec("PRAGMA wal_autocheckpoint = 0;");
    sw.query("INSERT INTO steps (idx, label) VALUES (42, 'stale-cli-wal')").run();
    copyFileSync(staleFile, dstCliDb);
    copyFileSync(`${staleFile}-wal`, `${dstCliDb}-wal`);
    copyFileSync(`${staleFile}-shm`, `${dstCliDb}-shm`);
    sw.close();

    await expect(
      checkoutRefOrSession(regB, repo, {
        target: cliImp.session.slug,
        cwd: projDirB,
        to: "agy-cli",
      }),
    ).rejects.toThrow(/--force/);

    await checkoutRefOrSession(regB, repo, {
      target: cliImp.session.slug,
      cwd: projDirB,
      to: "agy-cli",
      force: true,
    });
    expect(existsSync(`${dstCliDb}-wal`)).toBe(false);
    expect(existsSync(`${dstCliDb}-shm`)).toBe(false);
    expect(checkSteps(dstCliDb)).toEqual(["cli-base", "cli-wal-only"]);
    expect(
      readdirSync(join(agyCliDirB, ".huma-backups")).some(
        (f) => f.startsWith(`conversation-${cliConvId}.`) && f.endsWith(".db"),
      ),
    ).toBe(true);

    // 2. Cross-surface: agy-cli .db snapshot restored into Desktop antigravity (--mode native)
    const cliToDesk = await checkoutRefOrSession(regB, repo, {
      target: cliImp.session.slug,
      cwd: projDirB,
      to: "antigravity",
      mode: "native",
    });
    expect(cliToDesk.kind).toBe("session_restored");
    if (cliToDesk.kind !== "session_restored") throw new Error("unexpected");
    const crossDeskDb = join(agyDeskDirB, "conversations", `${cliConvId}.db`);
    expect(cliToDesk.restore.nativePath).toBe(crossDeskDb);
    expect(checkSteps(crossDeskDb)).toEqual(["cli-base", "cli-wal-only"]);
    expect(readFileSync(join(agyDeskDirB, "brain", cliConvId, "spec.md"), "utf-8")).toContain(
      "CLI WAL Session",
    );
    expect(
      existsSync(join(agyDeskDirB, "brain", cliConvId, ".system_generated", "logs", "transcript.jsonl")),
    ).toBe(true);
    const deskSummariesB = readAntigravitySummaries(agyDeskDirB);
    expect(deskSummariesB.find((r) => r.conversationId === cliConvId)?.workspacePaths).toEqual([
      projDirB,
    ]);

    // 3. Cross-surface: Desktop antigravity .db snapshot restored into agy-cli
    const deskToCli = await checkoutRefOrSession(regB, repo, {
      target: deskImp.session.slug,
      cwd: projDirB,
      to: "agy-cli",
    });
    expect(deskToCli.kind).toBe("session_restored");
    if (deskToCli.kind !== "session_restored") throw new Error("unexpected");
    const crossCliDb = join(agyCliDirB, "conversations", `${deskConvId}.db`);
    expect(deskToCli.restore.nativePath).toBe(crossCliDb);
    expect(deskToCli.restore.launchCommand).toContain(`agy --resume ${deskConvId}`);
    expect(checkSteps(crossCliDb)).toEqual(["desktop-base", "desktop-wal-only"]);
    expect(readFileSync(join(agyCliDirB, "brain", deskConvId, "spec.md"), "utf-8")).toContain(
      "Desktop WAL Session",
    );
    const lastConvsB = JSON.parse(
      readFileSync(join(agyCliDirB, "cache", "last_conversations.json"), "utf-8"),
    ) as Record<string, string>;
    expect(lastConvsB[projDirB]).toBe(deskConvId);
  });
});
