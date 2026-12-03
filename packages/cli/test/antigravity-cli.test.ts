import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const CLI_ENTRY = resolve(import.meta.dir, "../src/index.ts");
const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function runHuma(
  args: string[],
  options: { humaHome: string; harnessHome: string; cwd: string },
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
  const proc = Bun.spawn(["bun", "run", CLI_ENTRY, ...args], {
    cwd: options.cwd,
    stdout: "pipe",
    stderr: "pipe",
    env: {
      ...process.env,
      HUMA_HOME: options.humaHome,
      HUMA_HARNESS_HOME: options.harnessHome,
      ANTIGRAVITY_LS_ADDRESS: "",
      ANTIGRAVITY_CSRF_TOKEN: "",
      NO_COLOR: "1",
    },
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

async function createRepo(): Promise<string> {
  const dir = join(createTempDir("huma-p2-repo-"), "sample-service");
  mkdirSync(dir, { recursive: true });
  const run = async (args: string[]) => {
    const proc = Bun.spawn(["git", "-C", dir, ...args], { stdout: "pipe", stderr: "pipe" });
    if ((await proc.exited) !== 0) {
      throw new Error(await new Response(proc.stderr).text());
    }
  };
  await run(["init", "-b", "main"]);
  await run(["config", "user.name", "Dev"]);
  await run(["config", "user.email", "dev@example.com"]);
  writeFileSync(join(dir, "main.ts"), "export const ok = true;\n");
  await run(["add", "."]);
  await run(["commit", "-m", "init"]);
  await run(["remote", "add", "origin", "git@github.com:acme/sample-service.git"]);
  return dir;
}

function seedAntigravityHome(projectDir: string): {
  harnessHome: string;
  convId: string;
  transcriptPath: string;
} {
  const harnessHome = createTempDir("huma-p2-harness-");
  const agyDir = join(harnessHome, ".gemini", "antigravity");
  const convId = "44444444-5555-6666-7777-888888888888";
  const convBrain = join(agyDir, "brain", convId);
  const logsDir = join(convBrain, ".system_generated", "logs");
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
    "Refactor Billing Pipeline",
    "Billing retry logic",
    2,
    "2026-12-01 03:00:00+00:00",
    JSON.stringify([pathToFileURL(projectDir).toString()]),
    "CASCADE_RUN_STATUS_IDLE",
    "agy-proj-777",
  );
  db.close();

  const transcriptPath = join(logsDir, "transcript.jsonl");
  writeFileSync(
    transcriptPath,
    [
      JSON.stringify({
        step_index: 0,
        source: "USER_EXPLICIT",
        type: "USER_INPUT",
        status: "DONE",
        created_at: "2026-12-01T02:50:00Z",
        content: "<USER_REQUEST>\nAdd idempotency keys to billing retries.\n</USER_REQUEST>",
      }),
      JSON.stringify({
        step_index: 1,
        source: "MODEL",
        type: "PLANNER_RESPONSE",
        status: "DONE",
        created_at: "2026-12-01T02:52:00Z",
        model: "gemini-4-neon-xhigh",
        content: "Added deterministic idempotency keys per invoice attempt.",
      }),
    ].join("\n") + "\n",
  );

  writeFileSync(join(convBrain, "billing_spec.md"), "# Billing Retry Spec\nIdempotent.\n");
  return { harnessHome, convId, transcriptPath };
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("huma CLI Phase 2 Antigravity integration", () => {
  test("list -> commit -> incremental commit -> diff -> historical checkout", async () => {
    const projectDir = await createRepo();
    const humaHome = createTempDir("huma-p2-home-");
    const { harnessHome, convId, transcriptPath } = seedAntigravityHome(projectDir);
    const ctx = { humaHome, harnessHome, cwd: projectDir };

    // 1. init
    expect((await runHuma(["init", "--device-id", "mac-p2"], ctx)).exitCode).toBe(0);

    // 2. list shows untracked live Antigravity session
    const list1 = await runHuma(["list", "--json"], ctx);
    expect(list1.exitCode).toBe(0);
    const list1Json = JSON.parse(list1.stdout);
    expect(list1Json.sessions).toHaveLength(0);
    expect(list1Json.untrackedLiveSessions).toHaveLength(1);
    expect(list1Json.untrackedLiveSessions[0].summary.conversationId).toBe(convId);

    // 3. commit automatically ingests Antigravity session + artifacts
    const commit1 = await runHuma(["commit", "-m", "Capture billing session", "--json"], ctx);
    expect(commit1.exitCode).toBe(0);
    const commit1Json = JSON.parse(commit1.stdout);
    expect(commit1Json.committed).toBe(true);
    expect(commit1Json.ingestion.created).toBe(1);
    expect(commit1Json.ingestion.totalTurnsAdded).toBe(2);
    expect(commit1Json.ingestion.totalArtifactsWritten).toBe(1);

    // 4. immediate second commit is a clean no-op
    const commitNoop = await runHuma(["commit", "--json"], ctx);
    expect(commitNoop.exitCode).toBe(0);
    expect(JSON.parse(commitNoop.stdout).committed).toBe(false);

    // 5. checkpoint v1
    const cp1 = await runHuma(["checkpoint", "billing-v1", "--json"], ctx);
    expect(cp1.exitCode).toBe(0);

    // 6. append a new live turn and run incremental commit
    writeFileSync(
      transcriptPath,
      readFileSync(transcriptPath, "utf-8") +
        JSON.stringify({
          step_index: 2,
          source: "USER_EXPLICIT",
          type: "USER_INPUT",
          status: "DONE",
          created_at: "2026-12-01T03:05:00Z",
          content: "<USER_REQUEST>\nAlso emit Prometheus retry metrics.\n</USER_REQUEST>",
        }) +
        "\n",
    );

    const commit2 = await runHuma(["commit", "-m", "Add metrics turn", "--json"], ctx);
    expect(commit2.exitCode).toBe(0);
    const commit2Json = JSON.parse(commit2.stdout);
    expect(commit2Json.committed).toBe(true);
    expect(commit2Json.ingestion.updated).toBe(1);
    expect(commit2Json.ingestion.totalTurnsAdded).toBe(1);

    // 7. diff billing-v1..HEAD shows exact incremental turn
    const diffRes = await runHuma(["diff", "billing-v1", "HEAD", "--json"], ctx);
    expect(diffRes.exitCode).toBe(0);
    const diffJson = JSON.parse(diffRes.stdout);
    expect(diffJson.projects[0].sessions[0].turns).toHaveLength(1);
    expect(diffJson.projects[0].sessions[0].turns[0].contentPreview).toContain("Prometheus");

    // 8. checkout historical billing-v1 snapshot to portable Handoff bundle
    const checkoutHist = await runHuma(
      ["checkout", "billing-v1:refactor-billing-pipeline", "--handoff-only", "--json"],
      ctx,
    );
    expect(checkoutHist.exitCode).toBe(0);
    const checkoutHistJson = JSON.parse(checkoutHist.stdout);
    expect(checkoutHistJson.kind).toBe("session_restored");
    expect(checkoutHistJson.snapshot.turns).toHaveLength(2); // only v1 turns!
    expect(existsSync(checkoutHistJson.restore.handoffBundle.handoffPath)).toBe(true);
    const handoffText = readFileSync(checkoutHistJson.restore.handoffBundle.handoffPath, "utf-8");
    expect(handoffText).toContain("idempotency keys");
    expect(handoffText).not.toContain("Prometheus");
    expect(handoffText).toContain("billing_spec.md");

    // 9. checkout HEAD session to codex cross-harness handoff
    const checkoutCodex = await runHuma(
      ["checkout", "refactor-billing-pipeline", "--to", "codex", "--json"],
      ctx,
    );
    expect(checkoutCodex.exitCode).toBe(0);
    const checkoutCodexJson = JSON.parse(checkoutCodex.stdout);
    expect(checkoutCodexJson.snapshot.turns).toHaveLength(3);
    expect(checkoutCodexJson.restore.harness).toBe("codex");
    expect(checkoutCodexJson.restore.launchCommand).toContain("codex");
  }, 20_000);

  test("huma checkout --mode native --json omits raw Uint8Array binary bytes from stdout JSON", async () => {
    const humaHome = createTempDir("huma-agy-json-home-");
    const harnessHomeA = createTempDir("huma-agy-json-src-");
    const harnessHomeB = createTempDir("huma-agy-json-dst-");
    const projectDirA = join(createTempDir("huma-agy-json-proj-a-"), "app");
    const projectDirB = join(createTempDir("huma-agy-json-proj-b-"), "app");
    mkdirSync(projectDirA, { recursive: true });
    mkdirSync(projectDirB, { recursive: true });

    const convId = "33333333-4444-4555-8666-777777777777";
    const agyDirA = join(harnessHomeA, ".gemini", "antigravity");
    mkdirSync(join(agyDirA, "conversations"), { recursive: true });
    mkdirSync(join(agyDirA, "brain", convId, ".system_generated", "logs"), { recursive: true });

    // Create a real ~2 MiB SQLite .db (would inflate to ~50 MiB & hang if Uint8Array were serialized!)
    const dbConv = new Database(join(agyDirA, "conversations", `${convId}.db`));
    dbConv.exec(`
      CREATE TABLE trajectory_meta (trajectory_id text PRIMARY KEY, cascade_id text, trajectory_type integer, source integer);
      CREATE TABLE steps (idx integer PRIMARY KEY, step_type integer NOT NULL DEFAULT 0, status integer NOT NULL DEFAULT 0, step_payload blob);
      CREATE TABLE trajectory_metadata_blob (id text DEFAULT "main" PRIMARY KEY, data blob);
    `);
    dbConv.query("INSERT INTO trajectory_meta VALUES (?, ?, 4, 1)").run("traj-large-1", convId);
    const bigPayload = new Uint8Array(2 * 1024 * 1024);
    for (let i = 0; i < bigPayload.length; i += 1) bigPayload[i] = (i * 17) & 0xff;
    dbConv.query("INSERT INTO steps VALUES (0, 1, 2, ?)").run(bigPayload);
    dbConv.close();

    writeFileSync(
      join(agyDirA, "brain", convId, ".system_generated", "logs", "transcript.jsonl"),
      `${JSON.stringify({
        step_index: 0,
        source: "USER_EXPLICIT",
        type: "USER_INPUT",
        status: "DONE",
        created_at: "2026-12-01T04:00:00Z",
        content: "<USER_REQUEST>\nVerify JSON checkout performance on multi-MB DB.\n</USER_REQUEST>",
      })}\n`,
    );

    const sumDb = new Database(join(agyDirA, "conversation_summaries.db"));
    sumDb.exec(`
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
    sumDb
      .query(
        `INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?, '', '', '', '', 0)`,
      )
      .run(
        convId,
        "Large Native DB JSON Checkout",
        "Verify JSON checkout performance",
        1,
        "2026-12-01 04:00:00+00:00",
        JSON.stringify([pathToFileURL(projectDirA).toString()]),
        "CASCADE_RUN_STATUS_IDLE",
      );
    sumDb.close();

    const initRes = await runHuma(["init", "--device-id", "mac-json", "--json"], {
      humaHome,
      harnessHome: harnessHomeA,
      cwd: projectDirA,
    });
    expect(initRes.exitCode).toBe(0);

    const commitRes = await runHuma(["commit", "--all", "--json"], {
      humaHome,
      harnessHome: harnessHomeA,
      cwd: projectDirA,
    });
    expect(commitRes.exitCode).toBe(0);

    const startedMs = Date.now();
    const checkoutRes = await runHuma(
      ["checkout", "large-native-db-json-checkout", "--mode", "native", "--json"],
      {
        humaHome,
        harnessHome: harnessHomeB,
        cwd: projectDirB,
      },
    );
    const elapsedMs = Date.now() - startedMs;

    expect(checkoutRes.exitCode).toBe(0);
    // Compact metadata JSON (well under 32 KiB, NOT ~50 MiB raw byte array!)
    expect(checkoutRes.stdout.length).toBeLessThan(32 * 1024);
    expect(elapsedMs).toBeLessThan(10_000);

    const parsed = JSON.parse(checkoutRes.stdout) as {
      kind: string;
      snapshot: {
        artifacts: Array<{
          relativeName: string;
          isBlobPointer: boolean;
          pointer?: { sha256: string; sizeBytes: number };
          missingBlob: boolean;
          sizeBytes: number;
          content?: unknown;
        }>;
      };
      restore: { mode: string; conversationId: string; nativePath: string };
    };
    expect(parsed.kind).toBe("session_restored");
    expect(parsed.restore.mode).toBe("native");
    expect(parsed.restore.conversationId).toBe(convId);
    expect(existsSync(parsed.restore.nativePath)).toBe(true);

    const dbArt = parsed.snapshot.artifacts.find(
      (a) => a.relativeName === ".huma-native/antigravity/conversation.db",
    );
    expect(dbArt).toBeDefined();
    expect(dbArt!.isBlobPointer).toBe(true);
    expect(dbArt!.missingBlob).toBe(false);
    expect(dbArt!.sizeBytes).toBeGreaterThan(2 * 1024 * 1024);
    expect(dbArt!.pointer?.sha256).toBeTruthy();
    expect("content" in dbArt!).toBe(false);
  });
});
