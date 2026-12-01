import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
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

function createMockRcloneBin(): { binPath: string; cloudRoot: string } {
  const root = createTempDir("huma-cli-rclone-");
  const cloudRoot = join(root, "cloud");
  mkdirSync(cloudRoot, { recursive: true });
  const binPath = join(root, "mock-rclone");

  writeFileSync(
    binPath,
    `#!/usr/bin/env bun
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { dirname, join } from "node:path";
const CLOUD_ROOT = ${JSON.stringify(cloudRoot)};
const resolveRemote = (spec: string) => {
  const i = spec.indexOf(":");
  if (i === -1) return null;
  return join(CLOUD_ROOT, spec.slice(0, i), spec.slice(i + 1).replace(/^\\/+/, ""));
};
const args = process.argv.slice(2);
const cmd = args[0];
if (cmd === "version") { console.log("rclone v1.69.0-mock"); process.exit(0); }
if (cmd === "listremotes") { console.log("gdrive:"); console.log("r2:"); process.exit(0); }
if (cmd === "cat") {
  const t = resolveRemote(args[1] ?? "");
  if (!t || !existsSync(t)) process.exit(3);
  process.stdout.write(readFileSync(t));
  process.exit(0);
}
if (cmd === "copyto") {
  const s = resolveRemote(args[1] ?? "") ?? args[1]!;
  const d = resolveRemote(args[2] ?? "") ?? args[2]!;
  if (!existsSync(s)) process.exit(3);
  mkdirSync(dirname(d), { recursive: true });
  copyFileSync(s, d);
  process.exit(0);
}
if (cmd === "lsjson" || cmd === "lsf") {
  const t = resolveRemote(args[args.length - 1] ?? "");
  if (!t || !existsSync(t)) process.exit(3);
  console.log(cmd === "lsjson" ? JSON.stringify({ Size: statSync(t).size }) : t);
  process.exit(0);
}
if (cmd === "deletefile") {
  const t = resolveRemote(args[1] ?? "");
  if (t && existsSync(t)) rmSync(t, { force: true });
  process.exit(0);
}
process.exit(1);
`,
    "utf-8",
  );
  chmodSync(binPath, 0o755);
  return { binPath, cloudRoot };
}

async function runHuma(
  args: string[],
  options: { humaHome: string; harnessHome: string; cwd: string; rcloneBin: string },
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
  const proc = Bun.spawn(["bun", "run", CLI_ENTRY, ...args], {
    cwd: options.cwd,
    stdout: "pipe",
    stderr: "pipe",
    env: {
      ...process.env,
      HUMA_HOME: options.humaHome,
      HUMA_HARNESS_HOME: options.harnessHome,
      HUMA_RCLONE_BIN: options.rcloneBin,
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

function seedHarness(projectDir: string): { harnessHome: string; transcriptPath: string } {
  const harnessHome = createTempDir("huma-p3-harness-");
  const agyDir = join(harnessHome, ".gemini", "antigravity");
  const convId = "77777777-8888-9999-aaaa-bbbbbbbbbbbb";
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
    "Daemon Auto Sync Test",
    "Testing daemon",
    1,
    "2026-12-01 03:20:00+00:00",
    JSON.stringify([pathToFileURL(projectDir).toString()]),
    "CASCADE_RUN_STATUS_IDLE",
    "proj-p3",
  );
  db.close();

  const transcriptPath = join(logsDir, "transcript.jsonl");
  writeFileSync(
    transcriptPath,
    `${JSON.stringify({
      step_index: 0,
      source: "USER_EXPLICIT",
      type: "USER_INPUT",
      status: "DONE",
      created_at: "2026-12-01T03:20:00Z",
      content: "<USER_REQUEST>\nVerify daemon auto-snapshot and rclone push.\n</USER_REQUEST>",
    })}\n`,
  );

  return { harnessHome, transcriptPath };
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("huma CLI Phase 3 remote, sync, and daemon", () => {
  test("remote add/set-url/verify, sync via rclone://, and detached daemon start/status/auto-sync/stop", async () => {
    const projectDir = createTempDir("huma-p3-proj-");
    const humaHome = createTempDir("huma-p3-home-");
    const { harnessHome, transcriptPath } = seedHarness(projectDir);
    const { binPath: rcloneBin, cloudRoot } = createMockRcloneBin();
    const ctx = { humaHome, harnessHome, cwd: projectDir, rcloneBin };

    // 1. init
    expect((await runHuma(["init", "--device-id", "mac-daemon"], ctx)).exitCode).toBe(0);

    // 2. remote add rclone://gdrive/huma + verify
    const addRes = await runHuma(["remote", "add", "origin", "rclone://gdrive/huma", "--json"], ctx);
    expect(addRes.exitCode).toBe(0);
    expect(JSON.parse(addRes.stdout).kind).toBe("rclone");

    const verRes = await runHuma(["remote", "verify", "origin", "--json"], ctx);
    expect(verRes.exitCode).toBe(0);
    expect(JSON.parse(verRes.stdout).ok).toBe(true);

    // 3. huma sync ingests Antigravity session, commits, and pushes bundle to Google Drive mock
    const syncRes = await runHuma(["sync", "--json"], ctx);
    expect(syncRes.exitCode).toBe(0);
    const syncJson = JSON.parse(syncRes.stdout);
    expect(syncJson.localSnapshot.commit.committed).toBe(true);
    expect(syncJson.push.updated).toBe(true);
    expect(syncJson.push.manifestGeneration).toBe(1);
    expect(existsSync(join(cloudRoot, "gdrive", "huma", "manifest.json"))).toBe(true);

    // 4. Switch remote to r2 and back via set-url
    const sw1 = await runHuma(["remote", "set-url", "origin", "rclone://r2/huma", "--json"], ctx);
    expect(sw1.exitCode).toBe(0);
    expect(JSON.parse(sw1.stdout).url).toBe("rclone://r2/huma");
    const sw2 = await runHuma(["remote", "set-url", "origin", "rclone://gdrive/huma", "--json"], ctx);
    expect(sw2.exitCode).toBe(0);

    // 5. Detached daemon start -> verify running -> append live turn -> daemon auto-commits & pushes -> stop!
    try {
      const startRes = await runHuma(["daemon", "start", "--interval", "1", "--json"], ctx);
      expect(startRes.exitCode).toBe(0);
      const startJson = JSON.parse(startRes.stdout);
      expect(startJson.running).toBe(true);
      expect(startJson.pid).toBeGreaterThan(0);

      const statusRes = await runHuma(["daemon", "status", "--json"], ctx);
      expect(statusRes.exitCode).toBe(0);
      expect(JSON.parse(statusRes.stdout).running).toBe(true);

      // Append a brand-new turn to live transcript.jsonl while daemon is running
      writeFileSync(
        transcriptPath,
        readFileSync(transcriptPath, "utf-8") +
          JSON.stringify({
            step_index: 1,
            source: "MODEL",
            type: "PLANNER_RESPONSE",
            status: "DONE",
            created_at: "2026-12-01T03:21:00Z",
            model: "gemini-4-neon-xhigh",
            content: "Daemon automatically captured and pushed this reply!",
          }) +
          "\n",
      );

      // Poll up to 6s for daemon to commit and bump cloud manifest to generation >= 2
      const deadline = Date.now() + 6000;
      let pushedGen = 1;
      while (Date.now() < deadline) {
        const manifestRaw = readFileSync(join(cloudRoot, "gdrive", "huma", "manifest.json"), "utf-8");
        pushedGen = JSON.parse(manifestRaw).generation;
        if (pushedGen >= 2) break;
        await Bun.sleep(200);
      }
      expect(pushedGen).toBeGreaterThanOrEqual(2);
    } finally {
      // Always stop detached daemon so no background process leaks!
      const stopRes = await runHuma(["daemon", "stop", "--json"], ctx);
      expect(stopRes.exitCode).toBe(0);
      expect(JSON.parse(stopRes.stdout).stopped).toBe(true);
    }

    const afterStop = await runHuma(["daemon", "status", "--json"], ctx);
    expect(afterStop.exitCode).toBe(0);
    expect(JSON.parse(afterStop.stdout).running).toBe(false);

    // 6. Second machine onboarding via one-command `huma clone rclone://gdrive/huma`
    const humaHomeB = createTempDir("huma-p3-homeB-");
    const harnessHomeB = createTempDir("huma-p3-harnessB-");
    const cloneRes = await runHuma(
      ["clone", "rclone://gdrive/huma", "--device-id", "mac-b", "--json"],
      { humaHome: humaHomeB, harnessHome: harnessHomeB, cwd: projectDir, rcloneBin },
    );
    expect(cloneRes.exitCode).toBe(0);
    const cloneJson = JSON.parse(cloneRes.stdout);
    expect(cloneJson.pull.updated).toBe(true);
    expect(cloneJson.pull.diverged).toBe(false);
    expect(cloneJson.sessionsCount).toBe(1);
  }, 15_000);
});
