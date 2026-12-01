import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { SgitRepository } from "@sgit/core";
import {
  AdapterRegistry,
  AntigravityAdapter,
  checkoutRefOrSession,
  discoverLiveSessions,
  ingestLiveSessions,
} from "../src/index.ts";

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function createFakeGitProject(name: string): Promise<string> {
  const root = join(createTempDir("sgit-agy-proj-"), name);
  mkdirSync(root, { recursive: true });
  const run = async (args: string[]) => {
    const proc = Bun.spawn(["git", "-C", root, ...args], { stdout: "pipe", stderr: "pipe" });
    if ((await proc.exited) !== 0) {
      throw new Error(await new Response(proc.stderr).text());
    }
  };
  await run(["init", "-b", "main"]);
  await run(["config", "user.name", "Dev"]);
  await run(["config", "user.email", "dev@example.com"]);
  writeFileSync(join(root, "README.md"), `# ${name}\n`);
  await run(["add", "."]);
  await run(["commit", "-m", "initial"]);
  await run(["remote", "add", "origin", `https://github.com/acme/${name}.git`]);
  return root;
}

function createFakeAntigravityHome(projectPath: string): {
  homeDir: string;
  antigravityDir: string;
  mainConvId: string;
  globalConvId: string;
  subagentConvId: string;
  transcriptPath: string;
} {
  const homeDir = createTempDir("sgit-agy-home-");
  const antigravityDir = join(homeDir, ".gemini", "antigravity");
  const brainDir = join(antigravityDir, "brain");
  mkdirSync(brainDir, { recursive: true });

  const mainConvId = "11111111-2222-3333-4444-555555555555";
  const subagentConvId = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
  const globalConvId = "99999999-8888-7777-6666-555555555555";

  // Build real SQLite conversation_summaries.db matching Antigravity's schema
  const db = new Database(join(antigravityDir, "conversation_summaries.db"));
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

  const insert = db.query(`
    INSERT INTO conversation_summaries (
      conversation_id, title, preview, step_count, last_modified_time,
      workspace_uris, status, project_id, parent_conversation_id, nesting_depth
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
  `);

  insert.run(
    mainConvId,
    "Build Antigravity Adapter",
    "Parse transcript.jsonl and artifacts",
    6,
    "2026-12-01 03:00:00.123456+00:00",
    JSON.stringify([pathToFileURL(projectPath).toString()]),
    "CASCADE_RUN_STATUS_IDLE",
    "proj-uuid-123",
    "",
    0,
  );

  insert.run(
    subagentConvId,
    "",
    "Subagent research",
    4,
    "2026-12-01 02:55:00+00:00",
    JSON.stringify([pathToFileURL(projectPath).toString()]),
    "CASCADE_RUN_STATUS_IDLE",
    "proj-uuid-123",
    mainConvId,
    1,
  );

  insert.run(
    globalConvId,
    "General Architecture Notes",
    "Outside project chat",
    2,
    "2026-12-01 02:30:00+00:00",
    "",
    "CASCADE_RUN_STATUS_IDLE",
    "outside-of-project",
    "",
    0,
  );
  db.close();

  // Populate main conversation transcript.jsonl + transcript_full.jsonl + artifacts
  const mainBrain = join(brainDir, mainConvId);
  const logsDir = join(mainBrain, ".system_generated", "logs");
  mkdirSync(logsDir, { recursive: true });

  const compactEntries = [
    {
      step_index: 0,
      source: "USER_EXPLICIT",
      type: "USER_INPUT",
      status: "DONE",
      created_at: "2026-12-01T02:45:00Z",
      content:
        "<USER_REQUEST>\nImplement the Antigravity adapter for sgit.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nLocal time: 2026-12-01\n</ADDITIONAL_METADATA>",
    },
    {
      step_index: 1,
      source: "MODEL",
      type: "PLANNER_RESPONSE",
      status: "DONE",
      created_at: "2026-12-01T02:46:00Z",
      model: "gemini-4-neon-xhigh",
      input_tokens: 1200,
      cache_read_tokens: 4000,
      output_tokens: 350,
      thinking: "Inspecting local SQLite schema and transcript format.",
      tool_calls: [
        {
          name: "read_file",
          args: { Path: JSON.stringify(join(projectPath, "README.md")) },
        },
      ],
    },
    {
      step_index: 2,
      source: "MODEL",
      type: "GENERIC",
      status: "DONE",
      created_at: "2026-12-01T02:46:05Z",
      content: "Created At: 2026-12-01\nOK",
    },
    {
      step_index: 3,
      source: "SYSTEM",
      type: "CHECKPOINT",
      status: "DONE",
      created_at: "2026-12-01T02:50:00Z",
      content: "TRUNCATED COMPACTION PREVIEW...",
      truncated_fields: ["content"],
    },
    {
      step_index: 4,
      source: "MODEL",
      type: "PLANNER_RESPONSE",
      status: "DONE",
      created_at: "2026-12-01T02:55:00Z",
      model: "gemini-4-neon-xhigh",
      input_tokens: 800,
      output_tokens: 420,
      content: "Antigravity adapter parser and SQLite reader are complete.",
    },
    {
      step_index: 5,
      source: "SYSTEM",
      type: "ERROR_MESSAGE",
      status: "DONE",
      created_at: "2026-12-01T02:56:00Z",
      error: "Transient network hiccup recovered",
    },
  ];

  const fullEntries = compactEntries.map((e, idx) =>
    idx === 3
      ? {
          ...e,
          content: "FULL UNTRUNCATED COMPACTION SUMMARY: All Phase 2 schemas verified.",
          truncated_fields: undefined,
        }
      : e,
  );

  const transcriptPath = join(logsDir, "transcript.jsonl");
  writeFileSync(transcriptPath, `${compactEntries.map((e) => JSON.stringify(e)).join("\n")}\n`);
  writeFileSync(
    join(logsDir, "transcript_full.jsonl"),
    `${fullEntries.map((e) => JSON.stringify(e)).join("\n")}\n`,
  );

  // Real user-facing artifacts + sidecar metadata
  writeFileSync(join(mainBrain, "design_plan.md"), "# Design Plan\nPhase 2 ready.\n");
  writeFileSync(
    join(mainBrain, "design_plan.md.metadata.json"),
    JSON.stringify({ summary: "Architecture plan for Phase 2 Antigravity adapter" }),
  );
  // Excluded internal/ephemeral dirs that MUST NOT be exported as artifacts
  mkdirSync(join(mainBrain, "scratch"), { recursive: true });
  writeFileSync(join(mainBrain, "scratch", "tmp.txt"), "scratch noise");
  mkdirSync(join(mainBrain, "task-42"), { recursive: true });
  writeFileSync(join(mainBrain, "task-42", "log.txt"), "task noise");
  mkdirSync(join(mainBrain, "browser_evidence"), { recursive: true });
  writeFileSync(join(mainBrain, "browser_evidence", "shot.png"), "noise");

  // Populate global conversation transcript
  const globalLogs = join(brainDir, globalConvId, ".system_generated", "logs");
  mkdirSync(globalLogs, { recursive: true });
  writeFileSync(
    join(globalLogs, "transcript.jsonl"),
    `${JSON.stringify({
      step_index: 0,
      source: "USER_EXPLICIT",
      type: "USER_INPUT",
      status: "DONE",
      created_at: "2026-12-01T02:25:00Z",
      content: "<USER_REQUEST>\nBrainstorm global session ideas\n</USER_REQUEST>",
    })}\n`,
  );

  return {
    homeDir,
    antigravityDir,
    mainConvId,
    globalConvId,
    subagentConvId,
    transcriptPath,
  };
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("AntigravityAdapter", () => {
  test("lists top-level conversations from SQLite DB, excludes subagents by default, and exports lossless turns + artifacts", async () => {
    const projectPath = await createFakeGitProject("my-app");
    const fixture = createFakeAntigravityHome(projectPath);
    const adapter = new AntigravityAdapter({ homeDir: fixture.homeDir });

    const det = await adapter.detect();
    expect(det.detected).toBe(true);

    // Default listing excludes subagents
    const allTop = await adapter.listSessions();
    expect(allTop.map((s) => s.conversationId).sort()).toEqual(
      [fixture.globalConvId, fixture.mainConvId].sort(),
    );

    // Project filter matches workspace_uris
    const projOnly = await adapter.listSessions({ projectPath });
    expect(projOnly).toHaveLength(1);
    expect(projOnly[0]!.conversationId).toBe(fixture.mainConvId);
    expect(projOnly[0]!.harnessProjectId).toBe("proj-uuid-123");

    // Opt-in subagent listing
    const withSub = await adapter.listSessions({ projectPath, includeSubagents: true });
    expect(withSub).toHaveLength(2);

    // Export main conversation
    const exported = await adapter.exportSession(fixture.mainConvId);
    expect(exported.meta.title).toBe("Build Antigravity Adapter");
    expect(exported.meta.sourceHarness).toBe("antigravity");
    expect(exported.meta.sourceConversationId).toBe(fixture.mainConvId);
    expect(exported.projectPath).toBe(projectPath);

    // 6 raw entries minus 1 GENERIC = 5 canonical turns
    expect(exported.turns).toHaveLength(5);
    expect(exported.turns[0]!.role).toBe("user");
    expect(exported.turns[0]!.content).toBe("Implement the Antigravity adapter for sgit.");

    // Tool-call planner response preserved with parsed tool args & token usage
    expect(exported.turns[1]!.role).toBe("assistant");
    expect(exported.turns[1]!.type).toBe("tool_call");
    expect(exported.turns[1]!.toolCalls?.[0]?.name).toBe("read_file");
    expect(exported.turns[1]!.usage?.inputTokens).toBe(1200);
    expect(exported.turns[1]!.usage?.cacheReadTokens).toBe(4000);

    // Truncated checkpoint resolved from transcript_full.jsonl!
    expect(exported.turns[2]!.type).toBe("checkpoint");
    expect(exported.turns[2]!.content).toContain("FULL UNTRUNCATED COMPACTION SUMMARY");

    // Error message captured cleanly
    expect(exported.turns[4]!.status).toBe("error");
    expect(exported.turns[4]!.content).toContain("Transient network hiccup");

    // Only real user artifact exported; metadata sidecar, scratch, task-*, browser_evidence excluded
    expect(exported.artifacts.map((a) => a.relativeName)).toEqual(["design_plan.md"]);
    expect(exported.artifacts[0]!.summary).toBe("Architecture plan for Phase 2 Antigravity adapter");
    expect(exported.contextMarkdown).toContain("Architecture plan for Phase 2 Antigravity adapter");

    // Opt-in includeToolResults includes GENERIC line
    const verboseExport = await adapter.exportSession(fixture.mainConvId, {
      includeToolResults: true,
    });
    expect(verboseExport.turns).toHaveLength(6);
  });

  test("performs incremental idempotent sync and supports historical checkout via ConversationService and Handoff", async () => {
    const projectPath = await createFakeGitProject("sync-app");
    const fixture = createFakeAntigravityHome(projectPath);
    const sgitHome = createTempDir("sgit-agy-sgit-");

    const repo = new SgitRepository({ sgitHome });
    await repo.init({ deviceId: "mac-dev" });

    // Capture mocked ConversationService HTTP call
    let capturedUrl = "";
    let capturedHeaders: Record<string, string> = {};
    let capturedBody: Record<string, unknown> = {};

    const mockFetch = (async (input: string | URL | Request, init?: RequestInit) => {
      capturedUrl = String(input);
      capturedHeaders = (init?.headers ?? {}) as Record<string, string>;
      capturedBody = JSON.parse(String(init?.body ?? "{}"));
      return new Response(
        JSON.stringify({
          conversation: {
            id: "restored-conv-uuid-999",
            annotations: { title: capturedBody.title },
          },
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );
    }) as unknown as typeof fetch;

    const adapter = new AntigravityAdapter({
      homeDir: fixture.homeDir,
      env: {
        ANTIGRAVITY_LS_ADDRESS: "127.0.0.1:42420",
        ANTIGRAVITY_CSRF_TOKEN: "secret-csrf-token",
      },
      fetchImpl: mockFetch,
    });
    const registry = new AdapterRegistry().register(adapter);

    // 1. Live discovery sees untracked session
    const liveBefore = await discoverLiveSessions(registry, repo, { cwd: projectPath });
    expect(liveBefore).toHaveLength(1);
    expect(liveBefore[0]!.syncState).toBe("untracked");

    // 2. First ingest + commit
    const ingest1 = await ingestLiveSessions(registry, repo, { cwd: projectPath });
    expect(ingest1.created).toBe(1);
    expect(ingest1.totalTurnsAdded).toBe(5);
    expect(ingest1.totalArtifactsWritten).toBe(1);
    await repo.commit({ cwd: projectPath, message: "Sync initial Antigravity session" });
    await repo.checkpoint({ name: "v1-sync", message: "After initial sync", cwd: projectPath });

    // 3. Re-ingest immediately -> 100% unchanged and clean working tree
    const ingest2 = await ingestLiveSessions(registry, repo, { cwd: projectPath });
    expect(ingest2.unchanged).toBe(1);
    expect(ingest2.totalTurnsAdded).toBe(0);
    expect(ingest2.totalArtifactsWritten).toBe(0);
    expect((await repo.status({ cwd: projectPath })).isClean).toBe(true);

    // 4. Append a brand new turn to live transcript.jsonl & re-ingest -> ONLY +1 turn added!
    const existingText = readFileSync(fixture.transcriptPath, "utf-8");
    writeFileSync(
      fixture.transcriptPath,
      `${existingText}${JSON.stringify({
        step_index: 6,
        source: "USER_EXPLICIT",
        type: "USER_INPUT",
        status: "DONE",
        created_at: "2026-12-01T03:05:00Z",
        content: "<USER_REQUEST>\nNow wire checkout into the CLI.\n</USER_REQUEST>",
      })}\n`,
    );

    const ingest3 = await ingestLiveSessions(registry, repo, { cwd: projectPath });
    expect(ingest3.updated).toBe(1);
    expect(ingest3.totalTurnsAdded).toBe(1);
    expect(ingest3.totalArtifactsWritten).toBe(0);
    await repo.commit({ cwd: projectPath, message: "Incremental Antigravity turn" });

    // 5. Checkout historical v1-sync snapshot via ConversationService
    const slug = ingest1.imported[0]!.session.slug;
    const checkoutV1 = await checkoutRefOrSession(registry, repo, {
      target: `v1-sync:${slug}`,
      cwd: projectPath,
      to: "antigravity",
    });

    expect(checkoutV1.kind).toBe("session_restored");
    if (checkoutV1.kind === "session_restored") {
      // Historical snapshot must contain only the 5 v1 turns, NOT turn #6!
      expect(checkoutV1.snapshot.turns).toHaveLength(5);
      expect(checkoutV1.restore.mode).toBe("conversation-service");
      expect(checkoutV1.restore.conversationId).toBe("restored-conv-uuid-999");
      expect(existsSync(checkoutV1.restore.handoffBundle.handoffPath)).toBe(true);
      expect(
        existsSync(join(checkoutV1.restore.handoffBundle.artifactsDir, "design_plan.md")),
      ).toBe(true);

      // Verify exact Connect HTTP+JSON request contract
      expect(capturedUrl).toBe(
        "http://127.0.0.1:42420/product.v1.ConversationService/CreateConversation",
      );
      expect(capturedHeaders["Connect-Protocol-Version"]).toBe("1");
      expect(capturedHeaders["x-antigravity-csrf-token"]).toBe("secret-csrf-token");
      expect(capturedBody.projectId).toBe("proj-uuid-123");
      expect(capturedBody.title).toBe("[sgit] Build Antigravity Adapter");
    }

    // 6. Cross-harness checkout to claude-code produces portable Handoff bundle
    const checkoutClaude = await checkoutRefOrSession(registry, repo, {
      target: slug,
      cwd: projectPath,
      to: "claude-code",
    });
    expect(checkoutClaude.kind).toBe("session_restored");
    if (checkoutClaude.kind === "session_restored") {
      // HEAD snapshot has all 6 turns
      expect(checkoutClaude.snapshot.turns).toHaveLength(6);
      expect(checkoutClaude.restore.harness).toBe("claude-code");
      expect(checkoutClaude.restore.mode).toBe("handoff");
      expect(checkoutClaude.restore.launchCommand).toContain("claude");
    }
  });
});
