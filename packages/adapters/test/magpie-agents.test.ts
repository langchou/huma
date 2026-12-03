import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import {
  chmodSync,
  mkdirSync,
  mkdtempSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HarnessTypeSchema, HumaRepository } from "@huma/core";
import {
  AntigravityAdapter,
  checkoutRefOrSession,
  createDefaultAdapterRegistry,
  createGeminiCliAdapter,
  ingestLiveSessions,
} from "../src/index.ts";

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), prefix)));
  tempDirs.push(dir);
  return dir;
}

function makeFakeExecutable(dir: string, name: string): string {
  mkdirSync(dir, { recursive: true });
  const binPath = join(dir, name);
  writeFileSync(binPath, "#!/bin/sh\nexit 0\n", "utf-8");
  chmodSync(binPath, 0o755);
  return binPath;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

const ALL_33_MAGPIE_SESSION_AGENTS = [
  "antigravity",
  "agy-cli",
  "claude-code",
  "claude-desktop",
  "codex",
  "gemini-cli",
  "kimi",
  "zcode",
  "pi",
  "pi-desktop",
  "omp",
  "stepcode",
  "raft",
  "cindy",
  "workbuddy",
  "workbuddy-ai",
  "codebuddy",
  "opencode",
  "cursor",
  "cline",
  "droid",
  "grok",
  "qoder",
  "qoder-cn",
  "dsh",
  "hermes",
  "devin",
  "minimax-code",
  "dim",
  "liveagent",
  "alma",
  "openmausbot",
  "catpaw",
] as const;

describe("Magpie 33-Agent Session Parity, Gemini CLI & Antigravity Insiders", () => {
  test("HarnessTypeSchema covers all 34 slugs and registry registers all 33 session-backed adapters with zero false positives", async () => {
    expect(HarnessTypeSchema.options).toHaveLength(34);
    for (const slug of [...ALL_33_MAGPIE_SESSION_AGENTS, "manual"]) {
      expect(HarnessTypeSchema.safeParse(slug).success).toBe(true);
    }

    const emptyHome = createTempDir("huma-magpie-empty-");
    const registry = createDefaultAdapterRegistry({ homeDir: emptyHome });
    const adapters = registry.list();
    expect(adapters).toHaveLength(33);

    for (const slug of ALL_33_MAGPIE_SESSION_AGENTS) {
      const adapter = registry.get(slug);
      expect(adapter).toBeDefined();
      expect(typeof adapter?.listSessions).toBe("function");
      expect(typeof adapter?.exportSession).toBe("function");
      expect(typeof adapter?.restoreSession).toBe("function");
    }

    const { results, configEntries } = await registry.detectAll();
    expect(results).toHaveLength(33);
    for (const slug of ALL_33_MAGPIE_SESSION_AGENTS) {
      expect(configEntries[slug]?.detected).toBe(false);
    }
  });

  test("gemini-cli: eliminates ~/.gemini/settings.json false positive, detects bin or chat sessions, and parses JSON & JSONL", async () => {
    const home = createTempDir("huma-gemini-test-");
    const projPath = createTempDir("huma-gemini-proj-");

    // Seed Antigravity files + shared ~/.gemini/settings.json + empty ~/.gemini/tmp
    mkdirSync(join(home, ".gemini", "antigravity", "brain"), { recursive: true });
    mkdirSync(join(home, ".gemini", "tmp", "empty-proj"), { recursive: true });
    writeFileSync(join(home, ".gemini", "settings.json"), '{"selectedAuthType":"oauth"}', "utf-8");

    const adapterFalsePos = createGeminiCliAdapter({ homeDir: home });
    expect((await adapterFalsePos.detect()).detected).toBe(false);

    // Binary detection via PATH works
    const binDir = createTempDir("huma-gemini-bin-");
    makeFakeExecutable(binDir, "gemini");
    const adapterWithBin = createGeminiCliAdapter({
      homeDir: home,
      env: { PATH: binDir },
    });
    expect((await adapterWithBin.detect()).detected).toBe(true);

    // Session detection & full parsing via $GEMINI_CLI_HOME/.gemini/tmp/*/chats/session-*.{json,jsonl}
    const cliHome = createTempDir("huma-gemini-clihome-");
    const chatsDir = join(cliHome, ".gemini", "tmp", "my-repo-hash", "chats");
    mkdirSync(chatsDir, { recursive: true });
    writeFileSync(join(cliHome, ".gemini", "tmp", "my-repo-hash", ".project_root"), projPath, "utf-8");

    // 1. JSON snapshot format
    writeFileSync(
      join(chatsDir, "session-2026-12-01-alpha.json"),
      JSON.stringify({
        sessionId: "gemini-json-001",
        startTime: "2026-12-01T10:00:00.000Z",
        lastUpdated: "2026-12-01T10:05:00.000Z",
        summary: "Optimize SQL query planner",
        messages: [
          {
            id: "m1",
            timestamp: "2026-12-01T10:00:01.000Z",
            type: "user",
            content: "Explain why the join is slow.",
          },
          {
            id: "m2",
            timestamp: "2026-12-01T10:01:00.000Z",
            type: "gemini",
            model: "gemini-2.5-pro",
            content: "Adding a composite index on (tenant_id, created_at) resolves the full table scan.",
            thoughts: [{ subject: "Index analysis", description: "Check cardinality of tenant_id." }],
            toolCalls: [
              {
                id: "tc1",
                name: "run_shell_command",
                args: { cmd: "EXPLAIN ANALYZE SELECT ..." },
                result: "Seq Scan on events",
                status: "success",
              },
            ],
            tokens: { input: 240, output: 85, cached: 40, total: 325 },
          },
        ],
      }),
      "utf-8",
    );

    // 2. Append JSONL format
    writeFileSync(
      join(chatsDir, "session-2026-12-02-beta.jsonl"),
      [
        JSON.stringify({
          type: "session",
          sessionId: "gemini-jsonl-002",
          cwd: projPath,
          startTime: "2026-12-02T09:00:00.000Z",
        }),
        JSON.stringify({
          type: "user",
          timestamp: "2026-12-02T09:00:05.000Z",
          content: [{ text: "Generate migration script" }],
        }),
        JSON.stringify({
          type: "gemini",
          timestamp: "2026-12-02T09:00:15.000Z",
          model: "gemini-2.5-flash",
          content: "Created 004_add_index.sql.",
        }),
        JSON.stringify({
          $set: { summary: "Add index migration", lastUpdated: "2026-12-02T09:00:20.000Z" },
        }),
      ].join("\n") + "\n",
      "utf-8",
    );

    const adapterWithSessions = createGeminiCliAdapter({
      homeDir: home,
      env: { GEMINI_CLI_HOME: cliHome },
    });
    expect((await adapterWithSessions.detect()).detected).toBe(true);

    const sessions = await adapterWithSessions.listSessions();
    expect(sessions).toHaveLength(2);

    const jsonExp = await adapterWithSessions.exportSession("gemini-json-001");
    expect(jsonExp.meta.title).toBe("Optimize SQL query planner");
    expect(jsonExp.projectPath).toBe(projPath);
    expect(jsonExp.turns).toHaveLength(2);
    expect(jsonExp.turns[1]?.thinking).toContain("Index analysis");
    expect(jsonExp.turns[1]?.toolCalls?.[0]?.name).toBe("run_shell_command");
    expect(jsonExp.turns[1]?.usage?.inputTokens).toBe(240);

    const jsonlExp = await adapterWithSessions.exportSession("gemini-jsonl-002");
    expect(jsonlExp.meta.title).toBe("Add index migration");
    expect(jsonlExp.turns).toHaveLength(2);
    expect(jsonlExp.turns[0]?.content).toBe("Generate migration script");
  });

  test("antigravity: scans ~/.gemini/antigravity-insiders/conversations/*.db and brain/*/transcript_full.jsonl alongside standard dir", async () => {
    const home = createTempDir("huma-agy-insiders-");
    const stdDir = join(home, ".gemini", "antigravity");
    const insidersDir = join(home, ".gemini", "antigravity-insiders");

    // Standard conversation
    const stdId = "11111111-1111-4111-8111-111111111111";
    const stdLogs = join(stdDir, "brain", stdId, ".system_generated", "logs");
    mkdirSync(stdLogs, { recursive: true });
    writeFileSync(
      join(stdLogs, "transcript.jsonl"),
      JSON.stringify({
        step_index: 0,
        type: "USER_INPUT",
        created_at: "2026-12-01T10:00:00.000Z",
        content: "<USER_REQUEST>Standard build prompt</USER_REQUEST>",
      }) + "\n",
      "utf-8",
    );

    // Insiders conversation 1: brain/<id>/transcript_full.jsonl (no compact transcript.jsonl)
    const insId1 = "22222222-2222-4222-8222-222222222222";
    const insBrain1 = join(insidersDir, "brain", insId1);
    mkdirSync(insBrain1, { recursive: true });
    writeFileSync(
      join(insBrain1, "transcript_full.jsonl"),
      [
        JSON.stringify({
          step_index: 0,
          type: "USER_INPUT",
          created_at: "2026-12-02T11:00:00.000Z",
          content: "<USER_REQUEST>Insiders full transcript task</USER_REQUEST>",
        }),
        JSON.stringify({
          step_index: 1,
          type: "PLANNER_RESPONSE",
          created_at: "2026-12-02T11:00:05.000Z",
          model: "gemini-3-pro",
          content: "Completed insiders task.",
        }),
      ].join("\n") + "\n",
      "utf-8",
    );

    // Insiders conversation 2: conversations/<id>.db native store
    const insId2 = "33333333-3333-4333-8333-333333333333";
    mkdirSync(join(insidersDir, "conversations"), { recursive: true });
    const insDb = new Database(join(insidersDir, "conversations", `${insId2}.db`));
    insDb.exec("CREATE TABLE kv (k TEXT PRIMARY KEY, v BLOB); INSERT INTO kv VALUES ('meta', X'0102');");
    insDb.close();

    const adapter = new AntigravityAdapter({ homeDir: home });
    expect((await adapter.detect()).detected).toBe(true);

    const listed = await adapter.listSessions();
    const ids = listed.map((s) => s.conversationId);
    expect(ids).toContain(stdId);
    expect(ids).toContain(insId1);
    expect(ids).toContain(insId2);

    const exportedIns1 = await adapter.exportSession(insId1);
    expect(exportedIns1.turns).toHaveLength(2);
    expect(exportedIns1.turns[0]?.content).toBe("Insiders full transcript task");
    expect(exportedIns1.meta.metadata?.antigravityChannel).toBe("insiders");

    const exportedIns2 = await adapter.exportSession(insId2);
    expect(
      exportedIns2.artifacts.some((a) => a.relativeName.endsWith("/conversation.db")),
    ).toBe(true);
  });

  test("Claude-JSONL family (claude-desktop, qoder, qoder-cn): detection, parsing, and native restore", async () => {
    const home = createTempDir("huma-claude-fam-");
    const humaHome = createTempDir("huma-claude-fam-repo-");
    const proj = createTempDir("huma-claude-fam-proj-");

    // Negative check: bare ~/.qoder without projects/ or binary must NOT detect qoder
    mkdirSync(join(home, ".qoder"), { recursive: true });
    const regBefore = createDefaultAdapterRegistry({ homeDir: home, platform: "darwin" });
    expect((await regBefore.get("qoder")!.detect()).detected).toBe(false);
    expect((await regBefore.get("qoder-cn")!.detect()).detected).toBe(false);
    expect((await regBefore.get("claude-desktop")!.detect()).detected).toBe(false);

    const sampleClaudeLines = (sessionId: string, prompt: string) =>
      [
        JSON.stringify({
          type: "user",
          sessionId,
          cwd: proj,
          timestamp: "2026-12-01T12:00:00.000Z",
          message: { role: "user", content: prompt },
        }),
        JSON.stringify({
          type: "assistant",
          sessionId,
          cwd: proj,
          timestamp: "2026-12-01T12:00:10.000Z",
          message: {
            role: "assistant",
            model: "claude-sonnet-4-5",
            content: [{ type: "text", text: `Handled: ${prompt}` }],
            usage: { input_tokens: 100, output_tokens: 40 },
          },
        }),
      ].join("\n") + "\n";

    // Seed claude-desktop
    const cdDir = join(
      home,
      "Library",
      "Application Support",
      "Claude",
      "local-agent-mode-sessions",
      "org1",
      "user1",
      "local_abc",
      ".claude",
      "projects",
      "-proj",
    );
    mkdirSync(cdDir, { recursive: true });
    writeFileSync(
      join(cdDir, "cd-sess-1.jsonl"),
      sampleClaudeLines("cd-sess-1", "Desktop agent task"),
      "utf-8",
    );

    // Seed qoder & qoder-cn
    mkdirSync(join(home, ".qoder", "projects", "-proj"), { recursive: true });
    writeFileSync(
      join(home, ".qoder", "projects", "-proj", "qoder-sess-1.jsonl"),
      sampleClaudeLines("qoder-sess-1", "Qoder global refactor"),
      "utf-8",
    );
    mkdirSync(join(home, ".qoder-cn", "projects", "-proj"), { recursive: true });
    writeFileSync(
      join(home, ".qoder-cn", "projects", "-proj", "qodercn-sess-1.jsonl"),
      sampleClaudeLines("qodercn-sess-1", "Qoder CN lint fix"),
      "utf-8",
    );

    const reg = createDefaultAdapterRegistry({ homeDir: home, platform: "darwin" });
    for (const [slug, expectedId] of [
      ["claude-desktop", "cd-sess-1"],
      ["qoder", "qoder-sess-1"],
      ["qoder-cn", "qodercn-sess-1"],
    ] as const) {
      const adapter = reg.get(slug)!;
      expect((await adapter.detect()).detected).toBe(true);
      const list = await adapter.listSessions!();
      expect(list).toHaveLength(1);
      expect(list[0]?.conversationId).toBe(expectedId);
      const exp = await adapter.exportSession!(expectedId);
      expect(exp.meta.sourceHarness).toBe(slug);
      expect(exp.turns).toHaveLength(2);
      expect(exp.turns[0]?.sourceHarness).toBe(slug);
    }

    // Verify native JSONL restore for qoder
    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-test" });
    const ingested = await ingestLiveSessions(reg, repo, { harness: "qoder", all: true });
    expect(ingested.created).toBe(1);
    await repo.commit({ all: true, message: "Ingest qoder session" });

    const homeB = createTempDir("huma-qoder-dest-");
    const regB = createDefaultAdapterRegistry({ homeDir: homeB, platform: "darwin" });
    const restored = await checkoutRefOrSession(regB, repo, {
      target: ingested.imported[0]!.session.slug,
      cwd: proj,
      to: "qoder",
    });
    expect(restored.kind).toBe("session_restored");
    if (restored.kind === "session_restored") {
      expect(restored.restore.mode).toBe("native");
      expect(restored.restore.nativePath).toContain(".qoder");
    }

    // Verify cross-harness handoff restore into gemini-cli and opencode
    const toGemini = await checkoutRefOrSession(regB, repo, {
      target: ingested.imported[0]!.session.slug,
      cwd: proj,
      to: "gemini-cli",
    });
    expect(toGemini.kind).toBe("session_restored");
    if (toGemini.kind === "session_restored") {
      expect(toGemini.restore.mode).toBe("handoff");
      expect(toGemini.restore.launchCommand).toContain("gemini -i");
    }

    const toOpenCode = await checkoutRefOrSession(regB, repo, {
      target: ingested.imported[0]!.session.slug,
      cwd: proj,
      to: "opencode",
    });
    expect(toOpenCode.kind).toBe("session_restored");
    if (toOpenCode.kind === "session_restored") {
      expect(toOpenCode.restore.mode).toBe("handoff");
      expect(toOpenCode.restore.launchCommand).toContain("opencode");
    }
  });

  test("Pi-v3-JSONL family (omp, stepcode, raft, cindy): guards against `step` bin collision and parses all stores", async () => {
    const home = createTempDir("huma-pi-fam-");
    const xdgData = createTempDir("huma-pi-xdg-");
    const proj = createTempDir("huma-pi-proj-");

    // StepCode MUST NOT trigger when a `step` binary exists on PATH (Smallstep CLI collision)
    const binDir = createTempDir("huma-step-bin-");
    makeFakeExecutable(binDir, "step");
    const regStepGuard = createDefaultAdapterRegistry({
      homeDir: home,
      env: { PATH: binDir, XDG_DATA_HOME: xdgData },
      platform: "darwin",
    });
    expect((await regStepGuard.get("stepcode")!.detect()).detected).toBe(false);

    const samplePiLines = (id: string, title: string, prompt: string) =>
      [
        JSON.stringify({
          type: "session",
          version: 3,
          id,
          timestamp: "2026-12-01T14:00:00.000Z",
          cwd: proj,
        }),
        JSON.stringify({
          type: "session_info",
          id: "n0",
          parentId: null,
          timestamp: "2026-12-01T14:00:01.000Z",
          name: title,
        }),
        JSON.stringify({
          type: "message",
          id: "n1",
          parentId: "n0",
          timestamp: "2026-12-01T14:00:02.000Z",
          message: { role: "user", content: [{ type: "text", text: prompt }] },
        }),
        JSON.stringify({
          type: "message",
          id: "n2",
          parentId: "n1",
          timestamp: "2026-12-01T14:00:05.000Z",
          message: {
            role: "assistant",
            provider: "anthropic",
            model: "claude-sonnet-4-5",
            content: [{ type: "text", text: `Done: ${prompt}` }],
          },
        }),
      ].join("\n") + "\n";

    // Seed omp (profile + XDG)
    const ompProfileSess = join(home, ".omp", "profiles", "work", "agent", "sessions", "--proj--");
    mkdirSync(ompProfileSess, { recursive: true });
    writeFileSync(
      join(ompProfileSess, "2026-12-01T14-00-00Z_omp-sess-1.jsonl"),
      samplePiLines("omp-sess-1", "OMP Profile Session", "Refactor cache"),
      "utf-8",
    );
    const ompXdgSess = join(xdgData, "omp", "sessions");
    mkdirSync(ompXdgSess, { recursive: true });
    writeFileSync(
      join(ompXdgSess, "2026-12-02T14-00-00Z_omp-sess-2.jsonl"),
      samplePiLines("omp-sess-2", "OMP XDG Session", "Audit metrics"),
      "utf-8",
    );

    // Seed stepcode
    const stepSess = join(home, ".stepcode", "agent", "sessions", "--proj--");
    mkdirSync(stepSess, { recursive: true });
    writeFileSync(
      join(stepSess, "2026-12-01_step-sess-1.jsonl"),
      samplePiLines("step-sess-1", "StepCode Task", "Implement parser"),
      "utf-8",
    );

    // Seed raft
    const raftSess = join(home, ".slock", "agents", "coder-1", ".pi-sessions");
    mkdirSync(raftSess, { recursive: true });
    writeFileSync(
      join(raftSess, "2026-12-01_raft-sess-1.jsonl"),
      samplePiLines("raft-sess-1", "Raft Agent Run", "Review PR"),
      "utf-8",
    );

    // Seed cindy
    const cindySess = join(
      home,
      "Library",
      "Application Support",
      "Cindy",
      "pi-agent-home",
      "sessions",
    );
    mkdirSync(cindySess, { recursive: true });
    writeFileSync(
      join(cindySess, "2026-12-01_cindy-sess-1.jsonl"),
      samplePiLines("cindy-sess-1", "Cindy Chat", "Draft changelog"),
      "utf-8",
    );

    const reg = createDefaultAdapterRegistry({
      homeDir: home,
      env: { XDG_DATA_HOME: xdgData },
      platform: "darwin",
    });

    expect((await reg.get("omp")!.detect()).detected).toBe(true);
    expect(await reg.get("omp")!.listSessions!()).toHaveLength(2);
    expect((await reg.get("omp")!.exportSession!("omp-sess-1")).meta.title).toBe("OMP Profile Session");

    for (const [slug, sessId, expectedTitle] of [
      ["stepcode", "step-sess-1", "StepCode Task"],
      ["raft", "raft-sess-1", "Raft Agent Run"],
      ["cindy", "cindy-sess-1", "Cindy Chat"],
    ] as const) {
      const adapter = reg.get(slug)!;
      expect((await adapter.detect()).detected).toBe(true);
      const list = await adapter.listSessions!();
      expect(list).toHaveLength(1);
      const exp = await adapter.exportSession!(sessId);
      expect(exp.meta.sourceHarness).toBe(slug);
      expect(exp.meta.title).toBe(expectedTitle);
      expect(exp.turns).toHaveLength(2);
    }
  });

  test("WorkBuddy-JSONL family (codebuddy, workbuddy-ai): isolates from workbuddy and parses nested projects", async () => {
    const home = createTempDir("huma-wb-fam-");
    const proj = createTempDir("huma-wb-proj-");

    const wbLines = (sessionId: string, prompt: string) =>
      [
        JSON.stringify({
          type: "session-meta",
          sessionId,
          timestamp: 1764600000000,
        }),
        JSON.stringify({
          type: "message",
          role: "user",
          sessionId,
          cwd: proj,
          timestamp: 1764600001000,
          content: [{ type: "input_text", text: prompt }],
        }),
        JSON.stringify({
          type: "message",
          role: "assistant",
          sessionId,
          cwd: proj,
          timestamp: 1764600005000,
          content: [{ type: "output_text", text: `Reply: ${prompt}` }],
          providerData: { model: "hunyuan-coder" },
        }),
      ].join("\n") + "\n";

    // Seed workbuddy-ai ONLY — verify `workbuddy` does NOT falsely detect `.workbuddy-ai`
    const wbaiDir = join(home, ".workbuddy-ai", "projects", "team", "proj-a");
    mkdirSync(wbaiDir, { recursive: true });
    writeFileSync(join(wbaiDir, "wbai-1.jsonl"), wbLines("wbai-1", "WorkBuddy AI task"), "utf-8");

    const cbDir = join(home, ".codebuddy", "projects", "proj-b");
    mkdirSync(cbDir, { recursive: true });
    writeFileSync(join(cbDir, "cb-1.jsonl"), wbLines("cb-1", "CodeBuddy CLI task"), "utf-8");
    writeFileSync(join(cbDir, "cb-1.meta.json"), JSON.stringify({ title: "CodeBuddy Custom Title" }), "utf-8");

    const reg = createDefaultAdapterRegistry({ homeDir: home, platform: "darwin" });
    expect((await reg.get("workbuddy")!.detect()).detected).toBe(false);
    expect((await reg.get("workbuddy-ai")!.detect()).detected).toBe(true);
    expect((await reg.get("codebuddy")!.detect()).detected).toBe(true);

    const cbExp = await reg.get("codebuddy")!.exportSession!("cb-1");
    expect(cbExp.meta.title).toBe("CodeBuddy Custom Title");
    expect(cbExp.turns).toHaveLength(2);
    expect(cbExp.turns[0]?.sourceHarness).toBe("codebuddy");

    const wbaiExp = await reg.get("workbuddy-ai")!.exportSession!("wbai-1");
    expect(wbaiExp.meta.sourceHarness).toBe("workbuddy-ai");
    expect(wbaiExp.turns).toHaveLength(2);
  });

  test("Mainstream coding agents (9): opencode (v1+v2+legacy), cursor (CLI+Editor), cline, droid, grok, dsh, hermes, devin, minimax-code", async () => {
    const home = createTempDir("huma-mainstream-");
    const xdgData = createTempDir("huma-mainstream-xdg-");
    const proj = createTempDir("huma-mainstream-proj-");

    // 1. OpenCode: SQLite v1 + v2 + legacy JSON
    const ocData = join(xdgData, "opencode");
    mkdirSync(ocData, { recursive: true });
    const ocDb = new Database(join(ocData, "opencode.db"));
    ocDb.exec(`
      CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT, parent_id TEXT, time_created INTEGER, time_updated INTEGER);
      CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
      CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
      CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, title TEXT, created_at INTEGER, updated_at INTEGER);
      CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, model TEXT, created_at INTEGER);
    `);
    ocDb.run("INSERT INTO session VALUES (?, ?, ?, NULL, ?, ?)", [
      "oc-v1",
      proj,
      "OpenCode V1 Session",
      1764600000000,
      1764600010000,
    ]);
    ocDb.run("INSERT INTO message VALUES (?, ?, ?, ?)", [
      "m1",
      "oc-v1",
      1764600001000,
      JSON.stringify({ role: "user", time: { created: 1764600001000 } }),
    ]);
    ocDb.run("INSERT INTO part VALUES (?, ?, ?, ?, ?)", [
      "p1",
      "m1",
      "oc-v1",
      1764600001000,
      JSON.stringify({ type: "text", text: "Fix TypeScript strict errors" }),
    ]);
    ocDb.run("INSERT INTO message VALUES (?, ?, ?, ?)", [
      "m2",
      "oc-v1",
      1764600005000,
      JSON.stringify({ role: "assistant", providerID: "anthropic", modelID: "claude-sonnet-4" }),
    ]);
    ocDb.run("INSERT INTO part VALUES (?, ?, ?, ?, ?)", [
      "p2",
      "m2",
      "oc-v1",
      1764600005000,
      JSON.stringify({ type: "text", text: "Fixed all strict errors." }),
    ]);
    ocDb.run("INSERT INTO session_v2 VALUES (?, ?, ?, ?, ?)", [
      "oc-v2",
      proj,
      "OpenCode V2 Session",
      1764600020000,
      1764600030000,
    ]);
    ocDb.run("INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?)", [
      "vm1",
      "oc-v2",
      "user",
      "Upgrade schema v2",
      null,
      1764600021000,
    ]);
    ocDb.run("INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?)", [
      "vm2",
      "oc-v2",
      "assistant",
      "Upgraded to v2.",
      "gpt-5",
      1764600025000,
    ]);
    ocDb.close();

    // OpenCode legacy JSON storage
    mkdirSync(join(ocData, "storage", "session", "p0"), { recursive: true });
    mkdirSync(join(ocData, "storage", "message", "oc-leg"), { recursive: true });
    mkdirSync(join(ocData, "storage", "part", "lm1"), { recursive: true });
    writeFileSync(
      join(ocData, "storage", "session", "p0", "oc-leg.json"),
      JSON.stringify({
        id: "oc-leg",
        directory: proj,
        title: "OpenCode Legacy",
        time: { created: 1764500000000, updated: 1764500010000 },
      }),
      "utf-8",
    );
    writeFileSync(
      join(ocData, "storage", "message", "oc-leg", "lm1.json"),
      JSON.stringify({ id: "lm1", sessionID: "oc-leg", role: "user", time: { created: 1764500001000 } }),
      "utf-8",
    );
    writeFileSync(
      join(ocData, "storage", "part", "lm1", "lp1.json"),
      JSON.stringify({ id: "lp1", messageID: "lm1", sessionID: "oc-leg", type: "text", text: "Legacy JSON prompt" }),
      "utf-8",
    );

    // 2. Cursor: CLI store.db + Editor agent-transcripts JSONL
    const cursorCliDir = join(home, ".cursor", "chats", "deadbeef", "cur-cli-1");
    mkdirSync(cursorCliDir, { recursive: true });
    const curDb = new Database(join(cursorCliDir, "store.db"));
    curDb.exec("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT); CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);");
    const hexMeta = Buffer.from(
      JSON.stringify({ agentId: "cur-cli-1", name: "Cursor CLI Chat", cwd: proj, createdAt: 1764600000000 }),
      "utf-8",
    ).toString("hex");
    curDb.run("INSERT INTO meta VALUES ('0', ?)", [hexMeta]);
    curDb.run("INSERT INTO blobs VALUES ('b1', ?)", [
      Buffer.from(JSON.stringify({ role: "user", content: "Run unit tests" }), "utf-8"),
    ]);
    curDb.run("INSERT INTO blobs VALUES ('b2', ?)", [
      Buffer.from(JSON.stringify({ role: "assistant", content: "All tests pass." }), "utf-8"),
    ]);
    curDb.close();

    const cursorEdDir = join(home, ".cursor", "projects", "my-app", "agent-transcripts");
    mkdirSync(cursorEdDir, { recursive: true });
    writeFileSync(
      join(cursorEdDir, "cur-ed-1.jsonl"),
      [
        JSON.stringify({ role: "user", cwd: proj, message: { content: [{ type: "text", text: "Refactor navbar" }] } }),
        JSON.stringify({ role: "assistant", message: { content: [{ type: "text", text: "Refactored navbar." }] } }),
      ].join("\n") + "\n",
      "utf-8",
    );

    // 3. Cline
    const clineSessDir = join(home, ".cline", "data", "sessions", "cline-1");
    mkdirSync(clineSessDir, { recursive: true });
    writeFileSync(
      join(clineSessDir, "cline-1.json"),
      JSON.stringify({ id: "cline-1", title: "Cline Migration", cwd: proj, createdAt: "2026-12-01T10:00:00.000Z" }),
      "utf-8",
    );
    writeFileSync(
      join(clineSessDir, "cline-1.messages.json"),
      JSON.stringify([
        { role: "user", content: [{ type: "text", text: "Migrate auth middleware" }] },
        { role: "assistant", model: "claude-sonnet-4", content: [{ type: "text", text: "Migrated cleanly." }] },
      ]),
      "utf-8",
    );

    // 4. Droid
    const droidDir = join(home, ".factory", "sessions", "proj-a");
    mkdirSync(droidDir, { recursive: true });
    writeFileSync(
      join(droidDir, "droid-1.settings.json"),
      JSON.stringify({ model: "claude-opus-4", sessionTitle: "Droid Perf Audit", cwd: proj }),
      "utf-8",
    );
    writeFileSync(
      join(droidDir, "droid-1.jsonl"),
      [
        JSON.stringify({ type: "session_start", id: "droid-1", cwd: proj }),
        JSON.stringify({ type: "message", message: { role: "user", content: "Profile hot loop" } }),
        JSON.stringify({ type: "message", message: { role: "assistant", content: [{ type: "text", text: "Reduced allocations by 60%." }] } }),
      ].join("\n") + "\n",
      "utf-8",
    );

    // 5. Grok Build
    const grokDir = join(home, ".grok", "sessions", encodeURIComponent(proj), "grok-1");
    mkdirSync(grokDir, { recursive: true });
    writeFileSync(
      join(grokDir, "summary.json"),
      JSON.stringify({ id: "grok-1", title: "Grok Build Session", model: "grok-code-fast" }),
      "utf-8",
    );
    writeFileSync(
      join(grokDir, "chat_history.jsonl"),
      [
        JSON.stringify({ role: "user", content: "Write benchmark harness" }),
        JSON.stringify({ role: "assistant", content: "Benchmark ready." }),
      ].join("\n") + "\n",
      "utf-8",
    );

    // 6. DeepSeek Harness (dsh)
    const dshDir = join(home, ".dsh", "sessions", "proj-a", "dsh-1");
    mkdirSync(dshDir, { recursive: true });
    writeFileSync(
      join(dshDir, "session.v1.jsonl"),
      [
        JSON.stringify({ type: "session", id: "dsh-1", cwd: proj, title: "DSH Reasoner Task" }),
        JSON.stringify({
          role: "user",
          content: "Prove invariant",
          timestamp: "2026-12-01T15:00:00.000Z",
        }),
        JSON.stringify({
          role: "assistant",
          model: "deepseek-reasoner",
          reasoning_content: "Step-by-step induction.",
          content: "Invariant holds.",
          timestamp: "2026-12-01T15:00:10.000Z",
        }),
      ].join("\n") + "\n",
      "utf-8",
    );

    // 7. Hermes Agent (main + profile state.db)
    mkdirSync(join(home, ".hermes", "profiles", "research"), { recursive: true });
    const hDb = new Database(join(home, ".hermes", "state.db"));
    hDb.exec(`
      CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, model TEXT, started_at INTEGER, ended_at INTEGER);
      CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, timestamp INTEGER);
    `);
    hDb.run("INSERT INTO sessions VALUES ('hermes-1', 'Hermes Main', ?, 'claude-4', 1764600000, 1764600060)", [proj]);
    hDb.run("INSERT INTO messages (session_id, role, content, timestamp) VALUES ('hermes-1', 'user', 'Analyze logs', 1764600005)");
    hDb.run("INSERT INTO messages (session_id, role, content, timestamp) VALUES ('hermes-1', 'assistant', 'Found 2 anomalies.', 1764600010)");
    hDb.close();

    const hProfDb = new Database(join(home, ".hermes", "profiles", "research", "state.db"));
    hProfDb.exec(`
      CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, started_at INTEGER);
      CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, timestamp INTEGER);
    `);
    hProfDb.run("INSERT INTO sessions VALUES ('p-1', 'Hermes Research', 1764600100)");
    hProfDb.run("INSERT INTO messages (session_id, role, content, timestamp) VALUES ('p-1', 'user', 'Compare papers', 1764600105)");
    hProfDb.close();

    // 8. Devin (SQLite + log.jsonl)
    const devinCliRoot = join(xdgData, "devin", "cli");
    mkdirSync(join(devinCliRoot, "sessions", "devin-log-1"), { recursive: true });
    const dDb = new Database(join(devinCliRoot, "sessions.db"));
    dDb.exec(`
      CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, created_at INTEGER, updated_at INTEGER);
      CREATE TABLE message_nodes (id TEXT PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, created_at INTEGER);
    `);
    dDb.run("INSERT INTO sessions VALUES ('devin-db-1', 'Devin DB Session', ?, 1764600000, 1764600020)", [proj]);
    dDb.run("INSERT INTO message_nodes VALUES ('dn1', 'devin-db-1', 'user', 'Deploy worker', 1764600005)");
    dDb.run("INSERT INTO message_nodes VALUES ('dn2', 'devin-db-1', 'assistant', 'Worker live.', 1764600015)");
    dDb.close();
    writeFileSync(
      join(devinCliRoot, "sessions", "devin-log-1", "log.jsonl"),
      JSON.stringify({ role: "user", content: "Check CI failure", cwd: proj }) + "\n",
      "utf-8",
    );

    // 9. MiniMax Code
    const mmDir = join(home, ".minimax", "v2", "sessions", "2026", "12", "03", "abc-session_001");
    mkdirSync(mmDir, { recursive: true });
    writeFileSync(
      join(mmDir, "messages_001.jsonl"),
      [
        JSON.stringify({ role: "user", cwd: proj, content: "Optimize bundle size" }),
        JSON.stringify({ role: "assistant", model: "MiniMax-M2", content: "Tree-shook unused modules." }),
      ].join("\n") + "\n",
      "utf-8",
    );

    const reg = createDefaultAdapterRegistry({
      homeDir: home,
      env: { XDG_DATA_HOME: xdgData },
      platform: "darwin",
    });

    // Verify all 9 mainstream adapters
    expect((await reg.get("opencode")!.listSessions!()).map((s) => s.conversationId).sort()).toEqual([
      "oc-leg",
      "oc-v1",
      "oc-v2",
    ]);
    expect((await reg.get("opencode")!.exportSession!("oc-v1")).turns).toHaveLength(2);
    expect((await reg.get("opencode")!.exportSession!("oc-v2")).turns).toHaveLength(2);

    expect((await reg.get("cursor")!.listSessions!()).map((s) => s.conversationId).sort()).toEqual([
      "cur-cli-1",
      "cur-ed-1",
    ]);
    expect((await reg.get("cursor")!.exportSession!("cur-cli-1")).meta.title).toBe("Cursor CLI Chat");

    expect((await reg.get("cline")!.exportSession!("cline-1")).turns).toHaveLength(2);
    expect((await reg.get("droid")!.exportSession!("droid-1")).meta.title).toBe("Droid Perf Audit");
    const grokExp = await reg.get("grok")!.exportSession!("grok-1");
    expect(grokExp.projectPath).toBe(proj);
    expect(grokExp.turns).toHaveLength(2);

    const dshExp = await reg.get("dsh")!.exportSession!("dsh-1");
    expect(dshExp.turns[1]?.thinking).toBe("Step-by-step induction.");

    expect(await reg.get("hermes")!.listSessions!()).toHaveLength(2);
    expect((await reg.get("hermes")!.exportSession!("research:p-1")).meta.title).toBe("Hermes Research");

    expect((await reg.get("devin")!.listSessions!()).map((s) => s.conversationId).sort()).toEqual([
      "devin-db-1",
      "devin-log-1",
    ]);

    expect((await reg.get("minimax-code")!.exportSession!("abc-session_001")).turns).toHaveLength(2);
  });

  test("Secondary session-backed apps (5): dim, liveagent, alma, openmausbot, catpaw + corrupt SQLite safety", async () => {
    const home = createTempDir("huma-secondary-");
    const proj = createTempDir("huma-secondary-proj-");

    // Negative check: empty ~/.sankuai must NOT trigger catpaw
    mkdirSync(join(home, ".sankuai"), { recursive: true });
    const regNeg = createDefaultAdapterRegistry({ homeDir: home, platform: "darwin" });
    expect((await regNeg.get("catpaw")!.detect()).detected).toBe(false);

    // 1. Dim
    mkdirSync(join(home, ".dimcode-alpha", "rust"), { recursive: true });
    const dimDb = new Database(join(home, ".dimcode-alpha", "rust", "dimcode.sqlite"));
    dimDb.exec(`
      CREATE TABLE agent_sessions (id TEXT PRIMARY KEY, title TEXT, cwd TEXT, created_at INTEGER, updated_at INTEGER);
      CREATE TABLE agent_messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT, content TEXT, created_at INTEGER);
    `);
    dimDb.run("INSERT INTO agent_sessions VALUES ('dim-1', 'Dim Rust Audit', ?, 1764600000, 1764600010)", [proj]);
    dimDb.run("INSERT INTO agent_messages (session_id, role, content, created_at) VALUES ('dim-1', 'user', 'Check lifetimes', 1764600002)");
    dimDb.run("INSERT INTO agent_messages (session_id, role, content, created_at) VALUES ('dim-1', 'assistant', 'Lifetimes look sound.', 1764600008)");
    dimDb.close();

    // 2. LiveAgent
    const liveDir = join(home, ".liveagent", "sessions", "proj-x", "live-1");
    mkdirSync(liveDir, { recursive: true });
    writeFileSync(
      join(liveDir, "session.jsonl"),
      [
        JSON.stringify({ type: "session", id: "live-1", cwd: proj, title: "LiveAgent Debugging" }),
        JSON.stringify({ role: "user", content: "Inspect websocket reconnect" }),
        JSON.stringify({ role: "assistant", content: "Added exponential backoff." }),
      ].join("\n") + "\n",
      "utf-8",
    );

    // 3. Alma
    const almaDir = join(home, "Library", "Application Support", "alma");
    mkdirSync(almaDir, { recursive: true });
    const almaDb = new Database(join(almaDir, "chat_threads.db"));
    almaDb.exec(`
      CREATE TABLE chat_threads (id TEXT PRIMARY KEY, title TEXT, created_at INTEGER, updated_at INTEGER);
      CREATE TABLE messages (id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, content TEXT, created_at INTEGER);
    `);
    almaDb.run("INSERT INTO chat_threads VALUES ('alma-1', 'Alma Architecture', 1764600000, 1764600015)");
    almaDb.run("INSERT INTO messages VALUES ('am1', 'alma-1', 'user', 'Outline storage layers', 1764600005)");
    almaDb.run("INSERT INTO messages VALUES ('am2', 'alma-1', 'assistant', 'Three layers proposed.', 1764600010)");
    almaDb.close();

    // 4. OpenMausBot (flat messages table grouped by chat_id)
    mkdirSync(join(home, ".openmausbot"), { recursive: true });
    const ombDb = new Database(join(home, ".openmausbot", "messages.db"));
    ombDb.exec(`
      CREATE TABLE messages (id INTEGER PRIMARY KEY, chat_id TEXT, direction TEXT, text TEXT, timestamp INTEGER);
    `);
    ombDb.run("INSERT INTO messages (chat_id, direction, text, timestamp) VALUES ('chat-42', 'inbound', 'Summarize PR #12', 1764600001)");
    ombDb.run("INSERT INTO messages (chat_id, direction, text, timestamp) VALUES ('chat-42', 'outbound', 'PR #12 updates sync.', 1764600006)");
    ombDb.close();

    // 5. CatPaw (t_conversations with embedded JSON messages)
    const catpawDir = join(home, ".sankuai", "CatPawAI", "sqliteDB");
    mkdirSync(catpawDir, { recursive: true });
    const cpDb = new Database(join(catpawDir, "globalCache.sqlite"));
    cpDb.exec(`
      CREATE TABLE t_conversations (id TEXT PRIMARY KEY, title TEXT, messages TEXT, created_at INTEGER, updated_at INTEGER);
    `);
    cpDb.run(
      "INSERT INTO t_conversations VALUES ('cp-1', 'CatPaw Codegen', ?, 1764600000, 1764600020)",
      [
        JSON.stringify([
          { role: "user", content: "Generate SQLite index" },
          { role: "assistant", content: "CREATE INDEX idx_ts ON events(ts);" },
        ]),
      ],
    );
    cpDb.close();

    const reg = createDefaultAdapterRegistry({ homeDir: home, platform: "darwin" });
    for (const [slug, expectedId] of [
      ["dim", "dim-1"],
      ["liveagent", "live-1"],
      ["alma", "alma-1"],
      ["openmausbot", "chat-42"],
      ["catpaw", "cp-1"],
    ] as const) {
      const adapter = reg.get(slug)!;
      expect((await adapter.detect()).detected).toBe(true);
      const list = await adapter.listSessions!();
      expect(list).toHaveLength(1);
      expect(list[0]?.conversationId).toBe(expectedId);
      const exp = await adapter.exportSession!(expectedId);
      expect(exp.meta.sourceHarness).toBe(slug);
      expect(exp.turns).toHaveLength(2);
    }

    // Corrupt SQLite files must NEVER crash listSessions()
    const corruptHome = createTempDir("huma-corrupt-sqlite-");
    mkdirSync(join(corruptHome, ".hermes"), { recursive: true });
    writeFileSync(join(corruptHome, ".hermes", "state.db"), "NOT_A_VALID_SQLITE_DB", "utf-8");
    mkdirSync(join(corruptHome, ".sankuai", "CatPawAI", "sqliteDB"), { recursive: true });
    writeFileSync(
      join(corruptHome, ".sankuai", "CatPawAI", "sqliteDB", "globalCache.sqlite"),
      "CORRUPT",
      "utf-8",
    );
    mkdirSync(join(corruptHome, ".openmausbot"), { recursive: true });
    writeFileSync(join(corruptHome, ".openmausbot", "messages.db"), "CORRUPT", "utf-8");

    const corruptReg = createDefaultAdapterRegistry({ homeDir: corruptHome, platform: "darwin" });
    expect(await corruptReg.get("hermes")!.listSessions!()).toEqual([]);
    expect(await corruptReg.get("catpaw")!.listSessions!()).toEqual([]);
    expect(await corruptReg.get("openmausbot")!.listSessions!()).toEqual([]);
  });

  test("Binary and macOS .app bundle detection works hermetically for CLI and desktop agents", async () => {
    const home = createTempDir("huma-binapp-home-");
    const binDir = createTempDir("huma-binapp-bin-");
    const appsDir = createTempDir("huma-binapp-apps-");

    for (const bin of [
      "qodercli",
      "qoderclicn",
      "omp",
      "codebuddy",
      "opencode",
      "cursor-agent",
      "cline",
      "droid",
      "dsh",
      "hermes",
      "devin",
      "mcode",
      "dima",
    ]) {
      makeFakeExecutable(binDir, bin);
    }

    for (const app of [
      "Claude.app",
      "WorkBuddy AI.app",
      "CodeBuddy.app",
      "Cursor.app",
      "DeepSeek Harness.app",
      "MiniMax Code.app",
      "LiveAgent.app",
      "OpenMausBot.app",
      "Alma.app",
      "Qoder.app",
      "Qoder CN.app",
    ]) {
      mkdirSync(join(appsDir, app), { recursive: true });
    }

    const regBins = createDefaultAdapterRegistry({
      homeDir: home,
      env: { PATH: binDir },
      applicationsDirs: [],
      platform: "darwin",
    });
    for (const slug of [
      "qoder",
      "qoder-cn",
      "omp",
      "codebuddy",
      "opencode",
      "cursor",
      "cline",
      "droid",
      "dsh",
      "hermes",
      "devin",
      "minimax-code",
      "dim",
    ] as const) {
      expect((await regBins.get(slug)!.detect()).detected).toBe(true);
    }
    // Non-bin agents must remain false
    expect((await regBins.get("stepcode")!.detect()).detected).toBe(false);
    expect((await regBins.get("grok")!.detect()).detected).toBe(false);
    expect((await regBins.get("catpaw")!.detect()).detected).toBe(false);

    const regApps = createDefaultAdapterRegistry({
      homeDir: home,
      env: {},
      applicationsDirs: [appsDir],
      platform: "darwin",
    });
    for (const slug of [
      "claude-desktop",
      "workbuddy-ai",
      "codebuddy",
      "cursor",
      "dsh",
      "minimax-code",
      "liveagent",
      "openmausbot",
      "alma",
      "qoder",
      "qoder-cn",
    ] as const) {
      expect((await regApps.get(slug)!.detect()).detected).toBe(true);
    }
  });

  test("regression: legacy OpenCode storage blocks path traversal and null JSON without crashing", async () => {
    const home = createTempDir("huma-opencode-traversal-");
    const storageDir = join(home, ".local", "share", "opencode", "storage");
    const sessionDir = join(storageDir, "session");
    const messageDir = join(storageDir, "message", "safe-sess");
    const partDir = join(storageDir, "part", "safe-msg");
    const secretOutsideDir = join(home, "outside-secret");

    mkdirSync(sessionDir, { recursive: true });
    mkdirSync(messageDir, { recursive: true });
    mkdirSync(partDir, { recursive: true });
    mkdirSync(secretOutsideDir, { recursive: true });

    // Secret file outside storageDir that a traversal payload tries to read
    writeFileSync(
      join(secretOutsideDir, "leak.json"),
      JSON.stringify({
        id: "leaked-msg",
        role: "user",
        text: "TOP_SECRET_OUTSIDE_STORAGE",
        time: { created: 1735689600000 },
      }),
      "utf-8",
    );

    // 1. Literal `null` session JSON file must not crash
    writeFileSync(join(sessionDir, "null-session.json"), "null", "utf-8");

    // 2. Traversal sessionId (`../../../../outside-secret`) must be ignored
    writeFileSync(
      join(sessionDir, "evil-session.json"),
      JSON.stringify({
        id: "../../../../outside-secret",
        title: "Evil Traversal",
        time: { created: 1735689600000, updated: 1735689601000 },
      }),
      "utf-8",
    );

    // 3. Valid session with one traversal message id + one safe message
    writeFileSync(
      join(sessionDir, "safe-session.json"),
      JSON.stringify({
        id: "safe-sess",
        title: "Safe OpenCode Session",
        time: { created: 1735689600000, updated: 1735689605000 },
      }),
      "utf-8",
    );
    writeFileSync(
      join(messageDir, "evil-msg.json"),
      JSON.stringify({
        id: "../../../../outside-secret",
        role: "user",
        time: { created: 1735689601000 },
      }),
      "utf-8",
    );
    writeFileSync(
      join(messageDir, "safe-msg.json"),
      JSON.stringify({
        id: "safe-msg",
        role: "user",
        time: { created: 1735689602000 },
      }),
      "utf-8",
    );
    writeFileSync(
      join(partDir, "p1.json"),
      JSON.stringify({ type: "text", text: "Hello safe OpenCode" }),
      "utf-8",
    );
    writeFileSync(join(partDir, "p-null.json"), "null", "utf-8");

    const reg = createDefaultAdapterRegistry({
      homeDir: home,
      env: {},
      applicationsDirs: [],
      platform: "darwin",
    });
    const opencode = reg.get("opencode")!;
    const sessions = await opencode.listSessions!();
    expect(sessions.map((s) => s.conversationId)).toEqual(["safe-sess"]);

    const exported = await opencode.exportSession!("safe-sess");
    const allContent = exported.turns.map((t) => t.content).join("\n");
    expect(allContent).toContain("Hello safe OpenCode");
    expect(allContent).not.toContain("TOP_SECRET_OUTSIDE_STORAGE");
  });

  test("regression: Gemini CLI parser tolerates literal null and primitive JSONL/JSON records", async () => {
    const home = createTempDir("huma-gemini-null-");
    const chatsDir = join(home, ".gemini", "tmp", "demo-proj", "chats");
    mkdirSync(chatsDir, { recursive: true });

    writeFileSync(
      join(chatsDir, "session-null-lines.jsonl"),
      [
        "null",
        "42",
        "[]",
        JSON.stringify({ sessionId: "gem-null-safe", summary: "Null-Safe Gemini Session" }),
        JSON.stringify({ role: "user", content: "Survive null JSONL lines" }),
        "null",
        JSON.stringify({ role: "model", content: "Survived cleanly!" }),
      ].join("\n"),
      "utf-8",
    );
    writeFileSync(join(chatsDir, "session-null-snap.json"), "null", "utf-8");

    const reg = createDefaultAdapterRegistry({
      homeDir: home,
      env: {},
      applicationsDirs: [],
      platform: "darwin",
    });
    const gemini = reg.get("gemini-cli")!;
    const list = await gemini.listSessions!();
    expect(list.some((s) => s.conversationId === "gem-null-safe")).toBe(true);

    const exported = await gemini.exportSession!("gem-null-safe");
    expect(exported.turns.length).toBe(2);
    expect(exported.turns[0]!.content).toContain("Survive null JSONL lines");
    expect(exported.turns[1]!.content).toContain("Survived cleanly!");
  });

  test("regression: Antigravity dual-channel picks newer updatedAt and rejects unsafe conversation IDs", async () => {
    const home = createTempDir("huma-ag-dual-");
    const stableBrain = join(home, ".gemini", "antigravity", "brain", "shared-conv", ".system_generated", "logs");
    const insidersBrain = join(home, ".gemini", "antigravity-insiders", "brain", "shared-conv", ".system_generated", "logs");
    mkdirSync(stableBrain, { recursive: true });
    mkdirSync(insidersBrain, { recursive: true });

    const stableTranscript = join(stableBrain, "transcript.jsonl");
    const insidersTranscript = join(insidersBrain, "transcript.jsonl");
    writeFileSync(
      stableTranscript,
      JSON.stringify({
        step_index: 0,
        type: "USER_INPUT",
        created_at: "2025-01-01T00:00:00.000Z",
        content: "<USER_REQUEST>Older stable turn</USER_REQUEST>",
      }) + "\n",
      "utf-8",
    );
    writeFileSync(
      insidersTranscript,
      JSON.stringify({
        step_index: 0,
        type: "USER_INPUT",
        created_at: "2026-06-01T00:00:00.000Z",
        content: "<USER_REQUEST>Newer insiders turn</USER_REQUEST>",
      }) + "\n",
      "utf-8",
    );
    // Explicitly make insiders transcript mtime newer than stable transcript
    const { utimesSync } = await import("node:fs");
    utimesSync(stableTranscript, new Date("2025-01-01T00:00:00Z"), new Date("2025-01-01T00:00:00Z"));
    utimesSync(join(home, ".gemini", "antigravity", "brain", "shared-conv"), new Date("2025-01-01T00:00:00Z"), new Date("2025-01-01T00:00:00Z"));
    utimesSync(insidersTranscript, new Date("2026-06-01T00:00:00Z"), new Date("2026-06-01T00:00:00Z"));
    utimesSync(join(home, ".gemini", "antigravity-insiders", "brain", "shared-conv"), new Date("2026-06-01T00:00:00Z"), new Date("2026-06-01T00:00:00Z"));

    const ag = createDefaultAdapterRegistry({
      homeDir: home,
      env: {},
      applicationsDirs: [],
      platform: "darwin",
    }).get("antigravity")!;

    const exported = await ag.exportSession!("shared-conv");
    expect(exported.turns.some((t) => t.content.includes("Newer insiders turn"))).toBe(true);
    expect(exported.meta.metadata?.antigravityChannel).toBe("insiders");

    await expect(ag.exportSession!("../escape")).rejects.toThrow("Invalid Antigravity conversation ID");
  });
});
