import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { HumaRepository } from "@huma/core";
import {
  AdapterRegistry,
  AGY_CLI_NATIVE_ANNOTATIONS_KEY,
  AGY_CLI_NATIVE_DB_KEY,
  AGY_CLI_NATIVE_RAW_SUMMARY_KEY,
  AgyCliAdapter,
  ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY,
  ANTIGRAVITY_NATIVE_DB_KEY,
  ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY,
  AntigravityAdapter,
  bytesField,
  checkoutRefOrSession,
  CLI_SUMMARIES_PROTO_FILENAME,
  DESKTOP_SUMMARIES_PROTO_FILENAME,
  detectRunningAntigravityLanguageServer,
  discoverLiveSessions,
  encodeProtobufTimestamp,
  encodeProtoFields,
  extractRawSummaryFromSummariesProto,
  ingestLiveSessions,
  listSummariesStateConversationIds,
  parseProtoFields,
  patchCascadeTrajectorySummary,
  patchTrajectoryMetadataBlob,
  readBytesField,
  readStringField,
  readVarintField,
  resolveAntigravityMachineProjectId,
  stringField,
  synthesizeCascadeTrajectorySummary,
  upsertSummariesStateProto,
  varintField,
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

function buildSampleTrajectoryMetadata(opts: {
  workspaceUri: string;
  gitRootUri?: string;
  cascadeId: string;
  projectId: string;
  includeOpaqueField15?: boolean;
}): Uint8Array {
  const wsFields = [stringField(1, opts.workspaceUri)];
  if (opts.gitRootUri) {
    wsFields.push(stringField(2, opts.gitRootUri));
  }
  wsFields.push(bytesField(3, new Uint8Array(0)));
  wsFields.push(stringField(4, "main"));

  const fields = [
    bytesField(1, encodeProtoFields(wsFields)),
    bytesField(2, encodeProtobufTimestamp("2026-12-01T10:00:00.000Z")),
    stringField(3, "meta-uuid-orig"),
    stringField(6, opts.cascadeId),
    stringField(7, opts.workspaceUri),
  ];
  if (opts.includeOpaqueField15) {
    fields.push(bytesField(15, new Uint8Array([0xde, 0xad, 0xbe, 0xef, 0x42])));
  }
  fields.push(stringField(18, opts.projectId));
  fields.push(varintField(25, 1));
  return encodeProtoFields(fields);
}

function buildSampleRawSummary(opts: {
  title: string;
  stepCount: number;
  trajectoryId: string;
  cascadeId: string;
  workspaceUri: string;
  projectId: string;
}): Uint8Array {
  const meta = buildSampleTrajectoryMetadata({
    workspaceUri: opts.workspaceUri,
    gitRootUri: opts.workspaceUri,
    cascadeId: opts.cascadeId,
    projectId: opts.projectId,
    includeOpaqueField15: false,
  });
  const ws = encodeProtoFields([
    stringField(1, opts.workspaceUri),
    stringField(2, opts.workspaceUri),
    bytesField(3, new Uint8Array(0)),
    stringField(4, "main"),
  ]);
  return encodeProtoFields([
    stringField(1, opts.title),
    varintField(2, opts.stepCount),
    bytesField(3, encodeProtobufTimestamp("2026-12-01T10:05:00.000Z")),
    stringField(4, opts.trajectoryId),
    varintField(5, 2), // RUNNING on Machine A -> should normalize to 1 (IDLE) on restore
    bytesField(7, encodeProtobufTimestamp("2026-12-01T10:00:00.000Z")),
    bytesField(9, ws),
    bytesField(10, encodeProtobufTimestamp("2026-12-01T10:04:00.000Z")),
    bytesField(15, encodeProtoFields([stringField(1, opts.title)])),
    varintField(16, 2),
    bytesField(17, meta),
    varintField(22, 4), // Unknown trailing field that MUST be preserved verbatim
    varintField(28, 4),
  ]);
}

function createReal21ColSummariesDb(dbPath: string): Database {
  const db = new Database(dbPath);
  db.exec(`
    CREATE TABLE \`conversation_summaries\` (
      \`conversation_id\` text,
      \`title\` text NOT NULL DEFAULT "",
      \`preview\` text NOT NULL DEFAULT "",
      \`step_count\` integer NOT NULL DEFAULT 0,
      \`last_modified_time\` datetime NOT NULL,
      \`workspace_uris\` text NOT NULL,
      \`status\` text NOT NULL DEFAULT "",
      \`source\` text NOT NULL DEFAULT "",
      \`project_id\` text NOT NULL DEFAULT "",
      \`agent_name\` text NOT NULL DEFAULT "",
      \`parent_conversation_id\` text NOT NULL DEFAULT "",
      \`nesting_depth\` integer NOT NULL DEFAULT 0,
      \`battle_id\` text NOT NULL DEFAULT "",
      \`winning_conversation_id\` text NOT NULL DEFAULT "",
      \`not_fully_idle\` numeric NOT NULL DEFAULT false,
      \`killed\` numeric NOT NULL DEFAULT false,
      \`last_user_input_time\` datetime NOT NULL,
      \`last_user_input_step_index\` integer NOT NULL DEFAULT -1,
      \`app_data_dir\` text NOT NULL DEFAULT "",
      \`raw_summary\` blob,
      \`group_id\` text NOT NULL DEFAULT "",
      PRIMARY KEY (\`conversation_id\`)
    );
  `);
  return db;
}

describe("Antigravity Native Sync End-to-End (RC-1, RC-2, RC-3, RC-5)", () => {
  test("proto-wire: patches TrajectoryMetadata, CascadeTrajectorySummary, and SummariesState while preserving unknown fields & sibling conversations", () => {
    const convA = "11111111-aaaa-4bbb-8ccc-000000000001";
    const convExistingB = "22222222-aaaa-4bbb-8ccc-000000000002";
    const uriA = "file:///Users/alice/code/huma";
    const uriB = "file:///Users/bob/workspace/huma";
    const projIdA = "aaaa1111-0000-4000-8000-000000000001";
    const projIdB = "bbbb2222-0000-4000-8000-000000000002";

    // 1. Patch trajectory_metadata_blob preserving field 3, 6, 15 (opaque), 25, and ws field 4 ("main")
    const origMeta = buildSampleTrajectoryMetadata({
      workspaceUri: uriA,
      gitRootUri: uriA,
      cascadeId: convA,
      projectId: projIdA,
      includeOpaqueField15: true,
    });
    const patchedMeta = patchTrajectoryMetadataBlob(origMeta, {
      workspaceUris: [uriB],
      projectId: projIdB,
    });
    const parsedMeta = parseProtoFields(patchedMeta);
    expect(readStringField(parsedMeta, 3)).toBe("meta-uuid-orig");
    expect(readStringField(parsedMeta, 6)).toBe(convA);
    expect(readStringField(parsedMeta, 7)).toBe(uriB);
    expect(readStringField(parsedMeta, 18)).toBe(projIdB);
    expect(readVarintField(parsedMeta, 25)).toBe(1n);
    expect(Array.from(readBytesField(parsedMeta, 15)!)).toEqual([0xde, 0xad, 0xbe, 0xef, 0x42]);
    const ws1 = parseProtoFields(readBytesField(parsedMeta, 1)!);
    expect(readStringField(ws1, 1)).toBe(uriB);
    expect(readStringField(ws1, 2)).toBe(uriB);
    expect(readStringField(ws1, 4)).toBe("main");

    // 2. Patch raw_summary preserving unknown trailing fields 22 & 28 and normalizing status -> 1 (IDLE)
    const origRaw = buildSampleRawSummary({
      title: "Cross-Machine Sync Debug",
      stepCount: 8,
      trajectoryId: "traj-1234",
      cascadeId: convA,
      workspaceUri: uriA,
      projectId: projIdA,
    });
    const patchedRaw = patchCascadeTrajectorySummary(origRaw, {
      title: "Cross-Machine Sync Debug",
      workspaceUris: [uriB],
      projectId: projIdB,
      statusEnum: 1,
    });
    const parsedRaw = parseProtoFields(patchedRaw);
    expect(readStringField(parsedRaw, 1)).toBe("Cross-Machine Sync Debug");
    expect(readVarintField(parsedRaw, 2)).toBe(8n);
    expect(readStringField(parsedRaw, 4)).toBe("traj-1234");
    expect(readVarintField(parsedRaw, 5)).toBe(1n);
    expect(readVarintField(parsedRaw, 22)).toBe(4n);
    expect(readVarintField(parsedRaw, 28)).toBe(4n);
    const ws9 = parseProtoFields(readBytesField(parsedRaw, 9)!);
    expect(readStringField(ws9, 1)).toBe(uriB);
    const embeddedMeta = parseProtoFields(readBytesField(parsedRaw, 17)!);
    expect(readStringField(embeddedMeta, 7)).toBe(uriB);
    expect(readStringField(embeddedMeta, 18)).toBe(projIdB);

    // 3. Upsert into existing SummariesState without clobbering Machine B's existing conversation
    const existingRawB = synthesizeCascadeTrajectorySummary({
      title: "Machine B Existing Session",
      stepCount: 3,
      trajectoryId: "traj-b",
      cascadeId: convExistingB,
      createdAtIso: "2026-12-01T09:00:00.000Z",
      lastModifiedIso: "2026-12-01T09:10:00.000Z",
      workspaceUris: [uriB],
      projectId: projIdB,
    });
    const initialState = upsertSummariesStateProto(null, {
      conversationId: convExistingB,
      rawSummary: existingRawB,
      modTimeUnixSec: 1796100000,
      includeModTimeMap: true,
    });
    const mergedState = upsertSummariesStateProto(initialState, {
      conversationId: convA,
      rawSummary: patchedRaw,
      modTimeUnixSec: 1796109999,
      includeModTimeMap: true,
    });

    expect(listSummariesStateConversationIds(mergedState).sort()).toEqual(
      [convA, convExistingB].sort(),
    );
    expect(extractRawSummaryFromSummariesProto(mergedState, convExistingB)).toEqual(existingRawB);
    expect(extractRawSummaryFromSummariesProto(mergedState, convA)).toEqual(patchedRaw);

    // Re-upserting convA replaces its entry instead of duplicating
    const reUpserted = upsertSummariesStateProto(mergedState, {
      conversationId: convA,
      rawSummary: patchedRaw,
      modTimeUnixSec: 1796111111,
      includeModTimeMap: true,
    });
    expect(listSummariesStateConversationIds(reUpserted)).toHaveLength(2);
  });

  test("resolves Machine B projectId from ~/.gemini/config/projects/*.json and detects running Desktop LS safely", () => {
    const homeB = createTempDir("huma-proj-resolve-b-");
    const agyDirB = join(homeB, ".gemini", "antigravity");
    const projectsCfgDir = join(homeB, ".gemini", "config", "projects");
    const projGitFolder = join(homeB, "work", "huma");
    const projPlainFolder = join(homeB, "work", "notes");
    const unregisteredFolder = join(homeB, "work", "scratch");
    mkdirSync(projectsCfgDir, { recursive: true });
    mkdirSync(join(projGitFolder, "packages", "cli"), { recursive: true });
    mkdirSync(projPlainFolder, { recursive: true });
    mkdirSync(unregisteredFolder, { recursive: true });

    const gitProjUuid = "2d77229d-c05d-4be5-bff1-a495c5298657";
    const plainProjUuid = "d04a4d9c-e28f-40b6-885d-6f5522a315cb";

    writeFileSync(
      join(projectsCfgDir, `${gitProjUuid}.json`),
      JSON.stringify({
        id: gitProjUuid,
        name: "huma",
        projectResources: {
          resources: [{ gitFolder: { folderUri: pathToFileURL(projGitFolder).toString() } }],
        },
      }),
    );
    writeFileSync(
      join(projectsCfgDir, `${plainProjUuid}.json`),
      JSON.stringify({
        id: plainProjUuid,
        name: "notes",
        projectResources: {
          resources: [{ folderUri: pathToFileURL(projPlainFolder).toString() }],
        },
      }),
    );

    // Exact match on gitFolder.folderUri
    expect(
      resolveAntigravityMachineProjectId(agyDirB, {
        targetProjectPath: projGitFolder,
        fallbackProjectId: "outside-of-project",
      }),
    ).toBe(gitProjUuid);

    // Subdirectory prefix match
    expect(
      resolveAntigravityMachineProjectId(agyDirB, {
        targetProjectPath: join(projGitFolder, "packages", "cli"),
        fallbackProjectId: "outside-of-project",
      }),
    ).toBe(gitProjUuid);

    // Exact match on direct folderUri
    expect(
      resolveAntigravityMachineProjectId(agyDirB, {
        targetProjectPath: projPlainFolder,
        fallbackProjectId: "outside-of-project",
      }),
    ).toBe(plainProjUuid);

    // Unregistered directory falls back to "outside-of-project" (NEVER an orphaned UUID)
    expect(
      resolveAntigravityMachineProjectId(agyDirB, {
        targetProjectPath: unregisteredFolder,
        fallbackProjectId: "outside-of-project",
      }),
    ).toBe("outside-of-project");

    // Explicit --project-id overrides everything
    expect(
      resolveAntigravityMachineProjectId(agyDirB, {
        targetProjectPath: projGitFolder,
        explicitProjectId: "custom-explicit-id",
        fallbackProjectId: "outside-of-project",
      }),
    ).toBe("custom-explicit-id");

    // Running LS detection: temp dirs don't false-trigger; injected ps output matches Desktop only (ignores CLI)
    expect(detectRunningAntigravityLanguageServer(agyDirB).running).toBe(false);
    const psSample = [
      "1234 /Applications/Antigravity.app/Contents/Resources/bin/language_server --app_data_dir antigravity",
      "5678 /Users/bob/.local/bin/language_server --app_data_dir antigravity-cli",
    ].join("\n");
    const detected = detectRunningAntigravityLanguageServer(agyDirB, { psOutput: psSample });
    expect(detected.running).toBe(true);
    expect(detected.pids).toEqual([1234]);
  });

  test("Full 2-machine Antigravity Desktop native sync: captures WAL .db + raw_summary.pb + annotations.pbtxt, remaps trajectory_metadata_blob & projectId, merges agyhub_summaries_proto.pb, writes 21-col DB, and supports legacy v0.2.3 synthesis", async () => {
    const homeA = createTempDir("huma-e2e-desktop-a-");
    const homeB = createTempDir("huma-e2e-desktop-b-");
    const humaHome = createTempDir("huma-e2e-desktop-repo-");
    const projDirA = join(createTempDir("huma-e2e-proj-a-"), "payments");
    const projDirB = join(createTempDir("huma-e2e-proj-b-"), "payments");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const convId = "46068662-cb37-4635-81f1-1ba79e06e5e5";
    const trajId = "e6d96c1c-7cc3-4753-9efd-cbef3caad37c";
    const projIdA = "aaaa1111-1111-4111-8111-111111111111";
    const projIdB = "bbbb2222-2222-4222-8222-222222222222";
    const existingConvB = "99999999-aaaa-4bbb-8ccc-dddddddddddd";

    const agyDirA = join(homeA, ".gemini", "antigravity");
    const agyDirB = join(homeB, ".gemini", "antigravity");
    mkdirSync(join(agyDirA, "conversations"), { recursive: true });
    mkdirSync(join(agyDirA, "annotations"), { recursive: true });
    mkdirSync(join(agyDirA, "brain", convId, ".system_generated", "logs"), { recursive: true });
    mkdirSync(join(homeB, ".gemini", "config", "projects"), { recursive: true });
    mkdirSync(agyDirB, { recursive: true });

    // Register Machine B's project UUID in homeB/.gemini/config/projects/
    writeFileSync(
      join(homeB, ".gemini", "config", "projects", `${projIdB}.json`),
      JSON.stringify({
        id: projIdB,
        name: "payments",
        projectResources: {
          resources: [{ gitFolder: { folderUri: pathToFileURL(projDirB).toString() } }],
        },
      }),
    );

    // Seed Machine B with an existing agyhub_summaries_proto.pb containing existingConvB
    const existingSummaryB = synthesizeCascadeTrajectorySummary({
      title: "Pre-existing Machine B Chat",
      stepCount: 2,
      trajectoryId: "traj-existing-b",
      cascadeId: existingConvB,
      createdAtIso: "2026-12-01T08:00:00.000Z",
      lastModifiedIso: "2026-12-01T08:15:00.000Z",
      workspaceUris: [pathToFileURL(projDirB).toString()],
      projectId: projIdB,
    });
    writeFileSync(
      join(agyDirB, DESKTOP_SUMMARIES_PROTO_FILENAME),
      upsertSummariesStateProto(null, {
        conversationId: existingConvB,
        rawSummary: existingSummaryB,
        modTimeUnixSec: 1796090000,
        includeModTimeMap: true,
      }),
    );

    // Seed Machine A's live WAL conversations/<id>.db with trajectory_meta, steps (including WAL row), and trajectory_metadata_blob
    const uriA = pathToFileURL(projDirA).toString();
    const uriB = pathToFileURL(projDirB).toString();
    const convDbPathA = join(agyDirA, "conversations", `${convId}.db`);
    const writerA = new Database(convDbPathA);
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
      CREATE TABLE trajectory_metadata_blob (
        id text DEFAULT "main" PRIMARY KEY,
        data blob
      );
    `);
    writerA
      .query("INSERT INTO trajectory_meta (trajectory_id, cascade_id, trajectory_type, source) VALUES (?, ?, 4, 1)")
      .run(trajId, convId);
    writerA
      .query("INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?)")
      .run(
        buildSampleTrajectoryMetadata({
          workspaceUri: uriA,
          gitRootUri: uriA,
          cascadeId: convId,
          projectId: projIdA,
          includeOpaqueField15: true,
        }),
      );
    writerA
      .query("INSERT INTO steps (idx, step_type, status, step_payload) VALUES (?, 1, 2, ?)")
      .run(0, new TextEncoder().encode("step-0-user"));
    writerA.exec("PRAGMA wal_checkpoint(TRUNCATE);");
    writerA
      .query("INSERT INTO steps (idx, step_type, status, step_payload) VALUES (?, 2, 2, ?)")
      .run(1, new TextEncoder().encode("step-1-wal-assistant"));

    const rawSummaryA = buildSampleRawSummary({
      title: "Fix Native Sync End-to-End",
      stepCount: 2,
      trajectoryId: trajId,
      cascadeId: convId,
      workspaceUri: uriA,
      projectId: projIdA,
    });

    // Seed Machine A's 21-col conversation_summaries.db + a phantom CLI row that Desktop adapter MUST ignore
    const dbA = createReal21ColSummariesDb(join(agyDirA, "conversation_summaries.db"));
    dbA
      .query(
        `INSERT INTO conversation_summaries (
          conversation_id, title, preview, step_count, last_modified_time, workspace_uris,
          status, source, project_id, agent_name, parent_conversation_id, nesting_depth,
          last_user_input_time, last_user_input_step_index, app_data_dir, raw_summary, group_id
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        convId,
        "Fix Native Sync End-to-End",
        "Make Antigravity native sync work across machines.",
        2,
        "2026-12-01 10:05:00+00:00",
        JSON.stringify([uriA]),
        "CASCADE_RUN_STATUS_IDLE",
        "",
        projIdA,
        "",
        "",
        0,
        "2026-12-01 10:04:00+00:00",
        0,
        "antigravity",
        rawSummaryA,
        "",
      );
    dbA
      .query(
        `INSERT INTO conversation_summaries (
          conversation_id, title, preview, step_count, last_modified_time, workspace_uris,
          status, source, project_id, agent_name, parent_conversation_id, nesting_depth,
          last_user_input_time, last_user_input_step_index, app_data_dir, raw_summary, group_id
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        "cccccccc-dead-4beef-8000-000000000099",
        "Mirrored CLI Row",
        "Should be filtered out of Desktop adapter",
        10,
        "2026-12-01 10:00:00+00:00",
        JSON.stringify([uriA]),
        "CASCADE_RUN_STATUS_IDLE",
        "CORTEX_TRAJECTORY_SOURCE_CLI",
        "default-cli-project",
        "",
        "",
        0,
        "2026-12-01 09:59:00+00:00",
        0,
        "antigravity",
        null,
        "",
      );
    dbA.close();

    // Annotations + brain transcript + user artifact
    const annotationsContent = 'title:"Fix Native Sync End-to-End"  last_user_view_time:{seconds:1796111548  nanos:933000000}\n';
    writeFileSync(join(agyDirA, "annotations", `${convId}.pbtxt`), annotationsContent);
    writeFileSync(
      join(agyDirA, "brain", convId, ".system_generated", "logs", "transcript.jsonl"),
      [
        JSON.stringify({
          step_index: 0,
          source: "USER_EXPLICIT",
          type: "USER_INPUT",
          status: "DONE",
          created_at: "2026-12-01T10:04:00Z",
          content: "<USER_REQUEST>\nMake Antigravity native sync work across machines.\n</USER_REQUEST>",
        }),
        JSON.stringify({
          step_index: 1,
          source: "MODEL",
          type: "PLANNER_RESPONSE",
          status: "DONE",
          created_at: "2026-12-01T10:05:00Z",
          model: "gemini-4-neon",
          content: "Fixed all 6 root causes across capture, sync, and restore.",
        }),
      ].join("\n") + "\n",
    );
    writeFileSync(join(agyDirA, "brain", convId, "architecture.md"), "# Native Sync\n");

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    const adapterA = new AntigravityAdapter({ homeDir: homeA });
    const regA = new AdapterRegistry().register(adapterA);

    // RC-5: Desktop adapter filters out phantom CORTEX_TRAJECTORY_SOURCE_CLI row
    const listedA = await adapterA.listSessions();
    expect(listedA.map((s) => s.conversationId)).toEqual([convId]);
    expect(listedA[0]!.hasNativeStore).toBe(true);

    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    writerA.close();
    expect(ingest.created).toBe(1);
    await repo.commit({ all: true, message: "Capture Desktop Antigravity native mirror" });

    const slug = ingest.imported[0]!.session.slug;
    const fp = ingest.imported[0]!.projectFingerprint;
    const snap = await repo.getSessionAtRef("HEAD", fp, slug);
    expect(snap?.artifacts.some((a) => a.relativeName === ANTIGRAVITY_NATIVE_DB_KEY)).toBe(true);
    expect(snap?.artifacts.some((a) => a.relativeName === ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY)).toBe(true);
    expect(snap?.artifacts.some((a) => a.relativeName === ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY)).toBe(true);

    // Restore natively on fresh Machine B (with NO pre-existing conversation_summaries.db!)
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

    // Verify RC-1: agyhub_summaries_proto.pb preserves existingConvB AND adds convId with Machine B remapping
    const protoB = new Uint8Array(readFileSync(join(agyDirB, DESKTOP_SUMMARIES_PROTO_FILENAME)));
    expect(listSummariesStateConversationIds(protoB).sort()).toEqual(
      [convId, existingConvB].sort(),
    );
    const restoredRawSummary = extractRawSummaryFromSummariesProto(protoB, convId)!;
    expect(restoredRawSummary).toBeTruthy();
    const parsedRestoredSummary = parseProtoFields(restoredRawSummary);
    expect(readStringField(parsedRestoredSummary, 4)).toBe(trajId);
    expect(readVarintField(parsedRestoredSummary, 5)).toBe(1n); // Normalized to IDLE
    expect(readStringField(parseProtoFields(readBytesField(parsedRestoredSummary, 9)!), 1)).toBe(
      uriB,
    );
    const restoredEmbeddedMeta = parseProtoFields(readBytesField(parsedRestoredSummary, 17)!);
    expect(readStringField(restoredEmbeddedMeta, 7)).toBe(uriB);
    expect(readStringField(restoredEmbeddedMeta, 18)).toBe(projIdB);

    // Verify RC-2: fresh conversation_summaries.db has all 21 columns, app_data_dir="antigravity", non-NULL raw_summary
    const dbB = new Database(join(agyDirB, "conversation_summaries.db"), { readonly: true });
    const colsB = dbB
      .query<{ name: string }, []>("PRAGMA table_info(conversation_summaries)")
      .all()
      .map((c) => c.name);
    expect(colsB).toHaveLength(21);
    expect(colsB).toContain("app_data_dir");
    expect(colsB).toContain("raw_summary");
    expect(colsB).toContain("last_user_input_time");
    expect(colsB).toContain("last_user_input_step_index");
    expect(colsB).toContain("group_id");

    const rowB = dbB
      .query<
        {
          project_id: string;
          workspace_uris: string;
          app_data_dir: string;
          source: string;
          raw_summary: Uint8Array | null;
        },
        [string]
      >(
        "SELECT project_id, workspace_uris, app_data_dir, source, raw_summary FROM conversation_summaries WHERE conversation_id = ?",
      )
      .get(convId)!;
    dbB.close();
    expect(rowB.project_id).toBe(projIdB);
    expect(JSON.parse(rowB.workspace_uris)).toEqual([uriB]);
    expect(rowB.app_data_dir).toBe("antigravity");
    expect(rowB.source).toBe("");
    expect(rowB.raw_summary).toBeTruthy();
    expect(Array.from(new Uint8Array(rowB.raw_summary!))).toEqual(Array.from(restoredRawSummary));

    // Verify RC-3: conversations/<id>.db has BOTH steps + patched trajectory_metadata_blob (uriB & projIdB) + annotations.pbtxt
    const convDbB = new Database(join(agyDirB, "conversations", `${convId}.db`), { readonly: true });
    const stepsB = convDbB
      .query<{ idx: number; step_payload: Uint8Array }, []>("SELECT idx, step_payload FROM steps ORDER BY idx ASC")
      .all();
    const metaRowB = convDbB
      .query<{ data: Uint8Array }, []>("SELECT data FROM trajectory_metadata_blob WHERE id = 'main'")
      .get()!;
    convDbB.close();

    expect(stepsB).toHaveLength(2);
    expect(new TextDecoder().decode(stepsB[1]!.step_payload)).toBe("step-1-wal-assistant");
    const parsedConvMetaB = parseProtoFields(new Uint8Array(metaRowB.data));
    expect(readStringField(parsedConvMetaB, 7)).toBe(uriB);
    expect(readStringField(parsedConvMetaB, 18)).toBe(projIdB);
    expect(Array.from(readBytesField(parsedConvMetaB, 15)!)).toEqual([0xde, 0xad, 0xbe, 0xef, 0x42]);
    expect(readFileSync(join(agyDirB, "annotations", `${convId}.pbtxt`), "utf-8")).toBe(
      annotationsContent,
    );

    // Idempotent re-restore on Machine B succeeds without --force (collision guard compares patched DB!)
    const idempotent = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "antigravity",
      mode: "native",
    });
    expect(idempotent.kind).toBe("session_restored");

    // Legacy v0.2.3 commit fallback (NO raw_summary.pb and NO annotations.pbtxt) synthesizes valid proto & annotations!
    const homeC = createTempDir("huma-e2e-legacy-c-");
    const agyDirC = join(homeC, ".gemini", "antigravity");
    mkdirSync(agyDirC, { recursive: true });
    const legacySnapshot = {
      ...snap!,
      artifacts: snap!.artifacts.filter(
        (a) =>
          a.relativeName !== ANTIGRAVITY_NATIVE_RAW_SUMMARY_KEY &&
          a.relativeName !== ANTIGRAVITY_NATIVE_ANNOTATIONS_KEY,
      ),
    };
    const adapterC = new AntigravityAdapter({ homeDir: homeC });
    const legacyRestore = await adapterC.restoreSession(legacySnapshot, {
      paths: repo.paths,
      targetProjectPath: projDirB,
      mode: "native",
    });
    expect(legacyRestore.mode).toBe("native");
    const protoC = new Uint8Array(readFileSync(join(agyDirC, DESKTOP_SUMMARIES_PROTO_FILENAME)));
    const synthSummary = extractRawSummaryFromSummariesProto(protoC, convId)!;
    expect(synthSummary).toBeTruthy();
    expect(readStringField(parseProtoFields(synthSummary), 4)).toBe(trajId);
    expect(
      readStringField(parseProtoFields(readBytesField(parseProtoFields(synthSummary), 17)!), 18),
    ).toBe("outside-of-project"); // No config/projects JSON in homeC -> safe fallback!
    expect(readFileSync(join(agyDirC, "annotations", `${convId}.pbtxt`), "utf-8")).toContain(
      "Fix Native Sync End-to-End",
    );
  });

  test("Full agy-cli native sync: updates jetbox_summaries_proto.pb, 21-col DB (app_data_dir=antigravity-cli), conversation_metadata.json, annotations.pbtxt, and patches .db", async () => {
    const homeA = createTempDir("huma-e2e-cli-a-");
    const homeB = createTempDir("huma-e2e-cli-b-");
    const humaHome = createTempDir("huma-e2e-cli-repo-");
    const projDirA = join(createTempDir("huma-e2e-cli-proj-a-"), "api");
    const projDirB = join(createTempDir("huma-e2e-cli-proj-b-"), "api");
    mkdirSync(projDirA, { recursive: true });
    mkdirSync(projDirB, { recursive: true });

    const convId = "dc623223-7512-496e-a99a-e4467ab37fd7";
    const trajId = "9f663669-edda-49d8-b672-633d6dc76536";
    const cliDirA = join(homeA, ".gemini", "antigravity-cli");
    const cliDirB = join(homeB, ".gemini", "antigravity-cli");
    mkdirSync(join(cliDirA, "conversations"), { recursive: true });
    mkdirSync(join(cliDirA, "annotations"), { recursive: true });
    mkdirSync(join(cliDirA, "brain", convId, ".system_generated", "logs"), { recursive: true });
    mkdirSync(cliDirB, { recursive: true });

    const uriA = pathToFileURL(projDirA).toString();
    const uriB = pathToFileURL(projDirB).toString();

    const dbConvA = new Database(join(cliDirA, "conversations", `${convId}.db`));
    dbConvA.exec(`
      CREATE TABLE trajectory_meta (trajectory_id text PRIMARY KEY, cascade_id text, trajectory_type integer, source integer);
      CREATE TABLE steps (idx integer PRIMARY KEY, step_type integer NOT NULL DEFAULT 0, status integer NOT NULL DEFAULT 0, step_payload blob);
      CREATE TABLE trajectory_metadata_blob (id text DEFAULT "main" PRIMARY KEY, data blob);
    `);
    dbConvA.query("INSERT INTO trajectory_meta VALUES (?, ?, 4, 1)").run(trajId, convId);
    dbConvA
      .query("INSERT INTO trajectory_metadata_blob VALUES ('main', ?)")
      .run(
        buildSampleTrajectoryMetadata({
          workspaceUri: uriA,
          cascadeId: convId,
          projectId: "default-cli-project",
        }),
      );
    dbConvA.query("INSERT INTO steps VALUES (0, 1, 2, ?)").run(new TextEncoder().encode("cli-step-0"));
    dbConvA.close();

    const rawSummaryA = buildSampleRawSummary({
      title: "CLI Session Sync",
      stepCount: 1,
      trajectoryId: trajId,
      cascadeId: convId,
      workspaceUri: uriA,
      projectId: "default-cli-project",
    });

    const sumDbA = createReal21ColSummariesDb(join(cliDirA, "conversation_summaries.db"));
    sumDbA
      .query(
        `INSERT INTO conversation_summaries (
          conversation_id, title, preview, step_count, last_modified_time, workspace_uris,
          status, source, project_id, agent_name, parent_conversation_id, nesting_depth,
          last_user_input_time, last_user_input_step_index, app_data_dir, raw_summary, group_id
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        convId,
        "CLI Session Sync",
        "Inspect API routes",
        1,
        "2026-12-01 11:00:00+00:00",
        JSON.stringify([uriA]),
        "CASCADE_RUN_STATUS_IDLE",
        "",
        "default-cli-project",
        "",
        "",
        0,
        "2026-12-01 11:00:00+00:00",
        0,
        "antigravity-cli",
        rawSummaryA,
        "",
      );
    sumDbA.close();

    writeFileSync(join(cliDirA, "annotations", `${convId}.pbtxt`), 'title:"CLI Session Sync"\n');
    // Note: Intentionally NO transcript.jsonl to also test RC-5 native-store-only ingestion!

    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-a", blobThresholdBytes: 128 });
    const adapterA = new AgyCliAdapter({ homeDir: homeA });
    const regA = new AdapterRegistry().register(adapterA);

    const live = await discoverLiveSessions(regA, repo, { all: true });
    expect(live).toHaveLength(1);
    expect(live[0]!.summary.hasTranscript).toBe(false);
    expect(live[0]!.summary.hasNativeStore).toBe(true);

    const ingest = await ingestLiveSessions(regA, repo, { all: true });
    expect(ingest.created).toBe(1);
    await repo.commit({ all: true, message: "Capture native-only agy-cli session" });

    const slug = ingest.imported[0]!.session.slug;
    const fp = ingest.imported[0]!.projectFingerprint;
    const snap = await repo.getSessionAtRef("HEAD", fp, slug);
    expect(snap?.artifacts.some((a) => a.relativeName === AGY_CLI_NATIVE_DB_KEY)).toBe(true);
    expect(snap?.artifacts.some((a) => a.relativeName === AGY_CLI_NATIVE_RAW_SUMMARY_KEY)).toBe(true);
    expect(snap?.artifacts.some((a) => a.relativeName === AGY_CLI_NATIVE_ANNOTATIONS_KEY)).toBe(true);

    const adapterB = new AgyCliAdapter({ homeDir: homeB });
    const regB = new AdapterRegistry().register(adapterB);
    const restored = await checkoutRefOrSession(regB, repo, {
      target: slug,
      cwd: projDirB,
      to: "agy-cli",
    });
    expect(restored.kind).toBe("session_restored");

    // Verify jetbox_summaries_proto.pb (field 1 only, no field 2)
    const jetboxProto = new Uint8Array(readFileSync(join(cliDirB, CLI_SUMMARIES_PROTO_FILENAME)));
    const jetboxFields = parseProtoFields(jetboxProto);
    expect(jetboxFields.some((f) => f.fieldNumber === 1)).toBe(true);
    expect(jetboxFields.some((f) => f.fieldNumber === 2)).toBe(false);
    const restoredRawCli = extractRawSummaryFromSummariesProto(jetboxProto, convId)!;
    expect(restoredRawCli).toBeTruthy();
    expect(
      readStringField(parseProtoFields(readBytesField(parseProtoFields(restoredRawCli), 17)!), 7),
    ).toBe(uriB);

    // Verify 21-col DB + app_data_dir="antigravity-cli" + non-NULL raw_summary
    const sumDbB = new Database(join(cliDirB, "conversation_summaries.db"), { readonly: true });
    const rowCliB = sumDbB
      .query<{ app_data_dir: string; project_id: string; raw_summary: Uint8Array | null }, [string]>(
        "SELECT app_data_dir, project_id, raw_summary FROM conversation_summaries WHERE conversation_id = ?",
      )
      .get(convId)!;
    sumDbB.close();
    expect(rowCliB.app_data_dir).toBe("antigravity-cli");
    expect(rowCliB.project_id).toBe("default-cli-project");
    expect(rowCliB.raw_summary).toBeTruthy();

    // Verify cache/conversation_metadata.json updated cleanly
    const convMetaJson = JSON.parse(
      readFileSync(join(cliDirB, "cache", "conversation_metadata.json"), "utf-8"),
    ) as { conversations: Record<string, { is_internal: boolean; last_modified_time: string }> };
    expect(convMetaJson.conversations[convId]?.is_internal).toBe(false);
    expect(convMetaJson.conversations[convId]?.last_modified_time).toBeTruthy();
    expect(existsSync(join(cliDirB, "annotations", `${convId}.pbtxt`))).toBe(true);
  });
});
