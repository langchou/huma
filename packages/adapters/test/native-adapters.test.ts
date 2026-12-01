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
  ANTIGRAVITY_NATIVE_DB_KEY,
  ANTIGRAVITY_NATIVE_PB_KEY,
  AntigravityAdapter,
  checkoutRefOrSession,
  ClaudeCodeAdapter,
  CodexAdapter,
  encodeClaudeProjectPath,
  ingestLiveSessions,
  isValidSqliteBytes,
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

  test("Antigravity Native Mirror (.db WAL): captures live WAL .db + uncommitted -wal rows without mutating source, restores cleanly, cleans stale -wal/-shm, backs up on --force, and updates renamed project sessions", async () => {
    const homeA = createTempDir("huma-agy-wal-a-");
    const homeB = createTempDir("huma-agy-wal-b-");
    const humaHome = createTempDir("huma-agy-wal-repo-");
    const projDirA = join(createTempDir("huma-agy-wal-proj-a-"), "huma-app");
    const projDirB = join(createTempDir("huma-agy-wal-proj-b-"), "huma-app");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const convId = "66666666-7777-4888-8999-aaaaaaaaaaaa";
    const agyDirA = join(homeA, ".gemini", "antigravity");
    const agyDirB = join(homeB, ".gemini", "antigravity");
    mkdirSync(join(agyDirA, "conversations"), { recursive: true });
    mkdirSync(join(agyDirA, "brain", convId, ".system_generated", "logs"), { recursive: true });
    mkdirSync(agyDirB, { recursive: true });

    // Seed Machine A with live SQLite WAL conversation DB where row #2 lives ONLY in -wal!
    const srcConvDbPath = join(agyDirA, "conversations", `${convId}.db`);
    const writerA = new Database(srcConvDbPath);
    writerA.exec("PRAGMA journal_mode = WAL;");
    writerA.exec("PRAGMA wal_autocheckpoint = 0;");
    writerA.exec(`
      CREATE TABLE trajectory_meta (
        trajectory_id text PRIMARY KEY,
        cascade_id text,
        trajectory_type integer,
        source integer
      );
      CREATE TABLE steps (
        idx integer PRIMARY KEY,
        step_type integer NOT NULL DEFAULT 0,
        status integer NOT NULL DEFAULT 0,
        step_payload blob
      );
    `);
    writerA
      .query("INSERT INTO trajectory_meta (trajectory_id, cascade_id, trajectory_type, source) VALUES (?, ?, 1, 1)")
      .run(convId, convId);
    writerA
      .query("INSERT INTO steps (idx, step_type, status, step_payload) VALUES (?, 1, 2, ?)")
      .run(0, new TextEncoder().encode("persisted-step-0"));
    writerA.exec("PRAGMA wal_checkpoint(TRUNCATE);");
    // Uncheckpointed WAL row while writer connection remains open
    writerA
      .query("INSERT INTO steps (idx, step_type, status, step_payload) VALUES (?, 2, 2, ?)")
      .run(1, new TextEncoder().encode("wal-uncheckpointed-step-1"));

    const walBeforeSize = statSync(`${srcConvDbPath}-wal`).size;
    expect(walBeforeSize).toBeGreaterThan(0);

    writeFileSync(
      join(agyDirA, "brain", convId, ".system_generated", "logs", "transcript.jsonl"),
      [
        JSON.stringify({
          step_index: 0,
          source: "USER_EXPLICIT",
          type: "USER_INPUT",
          status: "DONE",
          created_at: "2026-12-01T14:00:00Z",
          content: "<USER_REQUEST>\nCapture SQLite WAL conversation database.\n</USER_REQUEST>",
        }),
        JSON.stringify({
          step_index: 1,
          source: "MODEL",
          type: "PLANNER_RESPONSE",
          status: "DONE",
          created_at: "2026-12-01T14:01:00Z",
          model: "gemini-4-neon",
          content: "Compacted WAL cleanly via isolated VACUUM INTO snapshot.",
        }),
      ].join("\n") + "\n",
    );
    writeFileSync(join(agyDirA, "brain", convId, "design.md"), "# SQLite WAL Mirror\n");

    // Use real modern Antigravity schema including `last_user_input_time datetime NOT NULL`
    const realSummariesSchema = `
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
        nesting_depth integer NOT NULL DEFAULT 0,
        last_user_input_time datetime NOT NULL
      );
    `;
    const dbA = new Database(join(agyDirA, "conversation_summaries.db"));
    dbA.exec("PRAGMA journal_mode = WAL;");
    dbA.exec(realSummariesSchema);
    dbA
      .query(
        `INSERT INTO conversation_summaries (
          conversation_id, title, preview, step_count, last_modified_time,
          workspace_uris, status, project_id, parent_conversation_id, nesting_depth, last_user_input_time
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        convId,
        "WAL DB Native Mirror",
        "Capture SQLite WAL conversation database.",
        2,
        "2026-12-01 14:01:00+00:00",
        JSON.stringify([pathToFileURL(projDirA).toString()]),
        "CASCADE_RUN_STATUS_IDLE",
        "proj-wal",
        "",
        0,
        "2026-12-01 14:00:00+00:00",
      );
    dbA.close();

    // Seed Machine B with pre-existing real-schema summaries DB
    const dbBInit = new Database(join(agyDirB, "conversation_summaries.db"));
    dbBInit.exec(realSummariesSchema);
    dbBInit.close();

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    const adapterA = new AntigravityAdapter({ homeDir: homeA });
    const regA = new AdapterRegistry().register(adapterA);

    // Ingest WHILE writerA still holds open WAL state!
    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    expect(ingest.created).toBe(1);
    // Source -wal was NOT truncated or mutated
    expect(statSync(`${srcConvDbPath}-wal`).size).toBe(walBeforeSize);
    writerA.close();

    await repo.commit({ all: true, message: "Capture Antigravity SQLite WAL mirror" });

    const slug = ingest.imported[0]!.session.slug;
    const fp = ingest.imported[0]!.projectFingerprint;
    const snap = await repo.getSessionAtRef("HEAD", fp, slug);
    const dbArt = snap?.artifacts.find((a) => a.relativeName === ANTIGRAVITY_NATIVE_DB_KEY);
    expect(dbArt).toBeTruthy();
    expect(dbArt!.isBlobPointer).toBe(true);
    expect(dbArt!.content).toBeTruthy();
    expect(isValidSqliteBytes(dbArt!.content!)).toBe(true);
    expect(snap?.artifacts.some((a) => a.relativeName === ANTIGRAVITY_NATIVE_PB_KEY)).toBe(false);

    // Restore natively onto Machine B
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

    const dstConvDbPath = join(agyDirB, "conversations", `${convId}.db`);
    expect(restored.restore.mode).toBe("native");
    expect(restored.restore.conversationId).toBe(convId);
    expect(restored.restore.nativePath).toBe(dstConvDbPath);
    expect(restored.restore.backupPath).toBeTruthy();
    expect(existsSync(restored.restore.backupPath!)).toBe(true);
    expect(existsSync(dstConvDbPath)).toBe(true);
    expect(existsSync(`${dstConvDbPath}-wal`)).toBe(false);
    expect(existsSync(`${dstConvDbPath}-shm`)).toBe(false);

    // Verify BOTH persisted row AND uncheckpointed WAL row survived in clean restored DB!
    const verifyB = new Database(dstConvDbPath, { readonly: true });
    const stepsB = verifyB
      .query<{ idx: number; step_payload: Uint8Array }, []>(
        "SELECT idx, step_payload FROM steps ORDER BY idx ASC",
      )
      .all();
    const jmB = verifyB.query<{ journal_mode: string }, []>("PRAGMA journal_mode").get();
    const qcB = verifyB.query<{ quick_check: string }, []>("PRAGMA quick_check").get();
    verifyB.close();

    expect(stepsB).toHaveLength(2);
    expect(new TextDecoder().decode(stepsB[0]!.step_payload)).toBe("persisted-step-0");
    expect(new TextDecoder().decode(stepsB[1]!.step_payload)).toBe("wal-uncheckpointed-step-1");
    expect(jmB?.journal_mode).toBe("delete");
    expect(qcB?.quick_check).toBe("ok");

    // Verify conversation_summaries.db upserted cleanly with remapped URI & NOT NULL last_user_input_time
    const rowsB = readAntigravitySummaries(agyDirB);
    expect(rowsB).toHaveLength(1);
    expect(rowsB[0]!.conversationId).toBe(convId);
    expect(rowsB[0]!.workspacePaths).toEqual([projDirB]);

    // Idempotent restore without --force succeeds when DB matches
    const idem = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "antigravity",
      mode: "native",
    });
    expect(idem.kind).toBe("session_restored");

    // Simulate Machine B having a diverged local WAL DB with stale -wal/-shm sidecars on disk
    const staleTmp = createTempDir("huma-stale-wal-");
    const staleStage = join(staleTmp, "stale.db");
    copyFileSync(dstConvDbPath, staleStage);
    const staleWriter = new Database(staleStage);
    staleWriter.exec("PRAGMA journal_mode = WAL;");
    staleWriter.exec("PRAGMA wal_autocheckpoint = 0;");
    staleWriter
      .query("INSERT INTO steps (idx, step_type, status, step_payload) VALUES (?, 3, 2, ?)")
      .run(99, new TextEncoder().encode("stale-machine-b-wal-row"));
    // Copy stale .db + -wal + -shm onto Machine B while staleWriter holds uncheckpointed frames
    copyFileSync(staleStage, dstConvDbPath);
    copyFileSync(`${staleStage}-wal`, `${dstConvDbPath}-wal`);
    copyFileSync(`${staleStage}-shm`, `${dstConvDbPath}-shm`);
    staleWriter.close();

    expect(existsSync(`${dstConvDbPath}-wal`)).toBe(true);
    expect(existsSync(`${dstConvDbPath}-shm`)).toBe(true);

    // Collision guard catches diverged WAL content and blocks overwrite without --force
    await expect(
      checkoutRefOrSession(regB, repo, {
        target: slug,
        cwd: projDirB,
        to: "antigravity",
        mode: "native",
      }),
    ).rejects.toThrow(/--force/);

    // With --force: backs up existing .db (+ -wal/-shm) into .huma-backups/, writes clean .db, and removes stale -wal/-shm
    const forced = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "antigravity",
      mode: "native",
      force: true,
    });
    expect(forced.kind).toBe("session_restored");
    expect(existsSync(`${dstConvDbPath}-wal`)).toBe(false);
    expect(existsSync(`${dstConvDbPath}-shm`)).toBe(false);

    const backupFiles = readdirSync(join(agyDirB, ".huma-backups"));
    expect(backupFiles.some((f) => f.startsWith(`conversation-${convId}.`) && f.endsWith(".db"))).toBe(true);
    expect(backupFiles.some((f) => f.startsWith(`conversation-${convId}.`) && f.endsWith(".db-wal"))).toBe(true);

    // Stale row 99 MUST NOT be replayed after restore!
    const verifyAfterForce = new Database(dstConvDbPath, { readonly: true });
    const stepsAfterForce = verifyAfterForce
      .query<{ idx: number }, []>("SELECT idx FROM steps ORDER BY idx ASC")
      .all();
    verifyAfterForce.close();
    expect(stepsAfterForce.map((r) => r.idx)).toEqual([0, 1]);

    // Missing mirror error clearly mentions both .db and .pb and huma >= 0.2.3
    const bareSess = await repo.createSession({
      cwd: projDirB,
      title: "Bare Antigravity Session",
      sourceHarness: "antigravity",
    });
    await repo.commit({ all: true, message: "Commit bare session" });
    await expect(
      checkoutRefOrSession(regB, repo, {
        target: bareSess.slug,
        cwd: projDirB,
        to: "antigravity",
        mode: "native",
      }),
    ).rejects.toThrow(/\.db or \.pb mirror.*0\.2\.3/);

    // Renamed project directory: deleting projDirA and re-ingesting updates existing tracked session instead of duplicating
    rmSync(projDirA, { recursive: true, force: true });
    writeFileSync(join(agyDirA, "brain", convId, "design.md"), "# Updated After Rename\n");
    const reingest = await ingestLiveSessions(regA, repo, { all: true });
    expect(reingest.created).toBe(0);
    expect(reingest.updated).toBe(1);
    expect(reingest.imported[0]!.projectFingerprint).toBe(fp);
    expect(reingest.imported[0]!.session.slug).toBe(slug);
  });
});
