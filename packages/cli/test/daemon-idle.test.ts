import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import {
  createHumaPaths,
  DaemonStateSchema,
  readDaemonState,
} from "@huma/core";
import {
  DAEMON_LAUNCH_AGENT_LABEL,
  generateLaunchAgentPlistXml,
  getLaunchAgentAutostartStatus,
  installLaunchAgentAutostart,
  uninstallLaunchAgentAutostart,
} from "../src/autostart.ts";
import {
  evaluateUploadEligibility,
  getSystemIdleSeconds,
  parseMacOsHidIdleSeconds,
} from "../src/daemon.ts";
import {
  formatAutostartStatusOutput,
  formatDaemonStatusOutput,
} from "../src/format.ts";

const REPO_ROOT = resolve(import.meta.dir, "../../..");
const CLI_ENTRY = resolve(import.meta.dir, "../src/index.ts");
const MACOS_APP_DIR = join(REPO_ROOT, "apps", "menubar-macos");
const MACOS_APP_PLIST = join(MACOS_APP_DIR, "Info.plist");
const MACOS_APP_SWIFT_SOURCES_DIR = join(MACOS_APP_DIR, "Sources", "HumaBar");
const MACOS_APP_SWIFT_MAIN = join(MACOS_APP_SWIFT_SOURCES_DIR, "main.swift");
const MACOS_APP_ICON_GEN = join(MACOS_APP_DIR, "scripts", "generate-icon.swift");
const tempDirs: string[] = [];

function listMacOsAppSwiftFiles(): string[] {
  return readdirSync(MACOS_APP_SWIFT_SOURCES_DIR)
    .filter((entry) => entry.endsWith(".swift"))
    .sort()
    .map((entry) => join(MACOS_APP_SWIFT_SOURCES_DIR, entry));
}

function resolveSwiftcBin(): string | null {
  if (existsSync("/usr/bin/swiftc")) {
    return "/usr/bin/swiftc";
  }
  return Bun.which("swiftc");
}

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function createMockRcloneBin(): { binPath: string; cloudRoot: string } {
  const root = createTempDir("huma-idle-rclone-");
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
if (cmd === "listremotes") { console.log("gdrive:"); process.exit(0); }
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
  options: { humaHome: string; harnessHome: string; cwd: string; rcloneBin?: string },
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
  const proc = Bun.spawn(["bun", "run", CLI_ENTRY, ...args], {
    cwd: options.cwd,
    stdout: "pipe",
    stderr: "pipe",
    env: {
      ...process.env,
      HUMA_HOME: options.humaHome,
      HUMA_HARNESS_HOME: options.harnessHome,
      ...(options.rcloneBin ? { HUMA_RCLONE_BIN: options.rcloneBin } : {}),
      HUMA_NO_UPDATE_CHECK: "1",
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
  const harnessHome = createTempDir("huma-idle-harness-");
  const agyDir = join(harnessHome, ".gemini", "antigravity");
  const convId = "11111111-2222-3333-4444-555555555555";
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
    "Idle Aware Daemon Test",
    "Testing two-phase daemon",
    1,
    "2026-12-01 04:00:00+00:00",
    JSON.stringify([pathToFileURL(projectDir).toString()]),
    "CASCADE_RUN_STATUS_IDLE",
    "proj-idle",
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
      created_at: "2026-12-01T04:00:00Z",
      content: "<USER_REQUEST>\nInitial turn before daemon starts.\n</USER_REQUEST>",
    })}\n`,
  );

  return { harnessHome, transcriptPath };
}

function appendTurn(transcriptPath: string, stepIndex: number, text: string): void {
  writeFileSync(
    transcriptPath,
    readFileSync(transcriptPath, "utf-8") +
      JSON.stringify({
        step_index: stepIndex,
        source: "MODEL",
        type: "PLANNER_RESPONSE",
        status: "DONE",
        created_at: `2026-12-01T04:0${stepIndex}:00Z`,
        model: "gemini-4-neon",
        content: text,
      }) +
      "\n",
  );
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("DaemonStateSchema backward compatibility & idle helpers", () => {
  test("parses legacy daemon-state.json without new telemetry fields cleanly", () => {
    const humaHome = createTempDir("huma-legacy-state-");
    const paths = createHumaPaths(humaHome);

    const legacyPayload = {
      status: "stopped",
      pid: null,
      startedAt: "2026-12-01T00:00:00Z",
      stoppedAt: "2026-12-01T01:00:00Z",
      intervalMs: 30000,
      remoteName: "origin",
      autoPush: true,
      totalTicks: 5,
      totalCommits: 2,
      totalSyncs: 2,
      lastTickAt: "2026-12-01T00:59:00Z",
      lastSync: null,
      lastError: null,
    };

    writeFileSync(paths.daemonStatePath, JSON.stringify(legacyPayload), "utf-8");
    const loaded = readDaemonState(paths);
    expect(loaded).not.toBeNull();
    expect(loaded!.phase).toBe("idle");
    expect(loaded!.paused).toBe(false);
    expect(loaded!.idleSeconds).toBe(60);
    expect(loaded!.pendingUpload).toBe(false);
    expect(loaded!.pendingUploadCommits).toBe(0);
    expect(loaded!.lastActivityAt).toBeNull();
    expect(loaded!.lastUploadAt).toBeNull();
    expect(loaded!.trackedSessionsCount).toBe(0);

    expect(DaemonStateSchema.parse(legacyPayload).idleSeconds).toBe(60);
  });

  test("parseMacOsHidIdleSeconds and getSystemIdleSeconds behave safely", async () => {
    expect(
      parseMacOsHidIdleSeconds('    | | |   "HIDIdleTime" = 2124545791\n'),
    ).toBeCloseTo(2.124545791, 6);
    expect(parseMacOsHidIdleSeconds("no idle field here")).toBeNull();

    expect(await getSystemIdleSeconds({ platform: "linux" })).toBeNull();

    if (process.platform === "darwin") {
      const idle = await getSystemIdleSeconds();
      expect(idle === null || (typeof idle === "number" && Number.isFinite(idle) && idle >= 0)).toBe(
        true,
      );
    }
  });

  test("evaluateUploadEligibility enforces quiet window, idle threshold, pause, and syncNow override", () => {
    // Blocked while paused
    expect(
      evaluateUploadEligibility({
        paused: true,
        autoPush: true,
        hasRemote: true,
        pendingUploadCommits: 2,
        periodicPullDue: false,
        idleSeconds: 60,
        harnessQuietSeconds: 120,
        systemIdleSeconds: 120,
      }),
    ).toEqual({ shouldUpload: false, reason: "paused" });

    // syncNow overrides pause and idle wait
    expect(
      evaluateUploadEligibility({
        paused: true,
        autoPush: true,
        hasRemote: true,
        pendingUploadCommits: 0,
        periodicPullDue: false,
        idleSeconds: 60,
        harnessQuietSeconds: 0,
        systemIdleSeconds: 0,
        forceSyncNow: true,
      }),
    ).toEqual({ shouldUpload: true, reason: "sync_now" });

    // Even when system HID is very idle, active harness writes (< min(idleSeconds, 15)) must defer upload
    expect(
      evaluateUploadEligibility({
        paused: false,
        autoPush: true,
        hasRemote: true,
        pendingUploadCommits: 1,
        periodicPullDue: false,
        idleSeconds: 60,
        harnessQuietSeconds: 10,
        systemIdleSeconds: 300,
      }),
    ).toEqual({ shouldUpload: false, reason: "waiting_for_harness_quiet" });

    // Harness quiet >= 15s, but user actively typing and harness quiet < 60s -> wait
    expect(
      evaluateUploadEligibility({
        paused: false,
        autoPush: true,
        hasRemote: true,
        pendingUploadCommits: 1,
        periodicPullDue: false,
        idleSeconds: 60,
        harnessQuietSeconds: 20,
        systemIdleSeconds: 2,
      }),
    ).toEqual({ shouldUpload: false, reason: "waiting_for_idle" });

    // Harness quiet >= 15s AND system HID idle >= 60s -> upload!
    expect(
      evaluateUploadEligibility({
        paused: false,
        autoPush: true,
        hasRemote: true,
        pendingUploadCommits: 1,
        periodicPullDue: false,
        idleSeconds: 60,
        harnessQuietSeconds: 16,
        systemIdleSeconds: 65,
      }),
    ).toEqual({ shouldUpload: true, reason: "idle_ready" });

    // Harness quiet >= 60s even when user is typing elsewhere (or non-macOS systemIdleSeconds=null) -> upload!
    expect(
      evaluateUploadEligibility({
        paused: false,
        autoPush: true,
        hasRemote: true,
        pendingUploadCommits: 1,
        periodicPullDue: false,
        idleSeconds: 60,
        harnessQuietSeconds: 61,
        systemIdleSeconds: null,
      }),
    ).toEqual({ shouldUpload: true, reason: "idle_ready" });

    // idleSeconds=0 disables deferral
    expect(
      evaluateUploadEligibility({
        paused: false,
        autoPush: true,
        hasRemote: true,
        pendingUploadCommits: 1,
        periodicPullDue: false,
        idleSeconds: 0,
        harnessQuietSeconds: 0,
        systemIdleSeconds: 0,
      }),
    ).toEqual({ shouldUpload: true, reason: "immediate_mode" });
  });
});

describe("Two-phase idle-aware daemon & control plane (pause / resume / sync-now)", () => {
  test("commits locally fast in Phase A while deferring remote upload until idle threshold elapses, then uploads automatically", async () => {
    const projectDir = createTempDir("huma-idle-proj-");
    const humaHome = createTempDir("huma-idle-home-");
    const { harnessHome, transcriptPath } = seedHarness(projectDir);
    const { binPath: rcloneBin, cloudRoot } = createMockRcloneBin();
    const ctx = { humaHome, harnessHome, cwd: projectDir, rcloneBin };
    const manifestPath = join(cloudRoot, "gdrive", "huma", "manifest.json");

    expect((await runHuma(["init", "--device-id", "mac-idle-test"], ctx)).exitCode).toBe(0);
    expect(
      (await runHuma(["remote", "add", "origin", "rclone://gdrive/huma", "--json"], ctx)).exitCode,
    ).toBe(0);

    // Baseline sync -> manifest generation 1
    const sync0 = await runHuma(["sync", "--json"], ctx);
    expect(sync0.exitCode).toBe(0);
    expect(JSON.parse(readFileSync(manifestPath, "utf-8")).generation).toBe(1);

    try {
      // Start daemon with fast poll (1s) and explicit 3s idle upload threshold
      const startRes = await runHuma(
        ["daemon", "start", "--interval", "1", "--idle-seconds", "3", "--json"],
        ctx,
      );
      expect(startRes.exitCode).toBe(0);
      const startJson = JSON.parse(startRes.stdout);
      expect(startJson.running).toBe(true);
      expect(startJson.state.idleSeconds).toBe(3);

      // Give startup tick a brief moment to settle
      await Bun.sleep(300);

      // Append a new live turn -> triggers Phase A local snapshot quickly, while Phase B waits 3s
      appendTurn(transcriptPath, 1, "Phase A local snapshot should happen before Phase B upload!");

      // Wait up to 2.2s for Phase A local commit to record pendingUpload=true
      let sawPendingLocalCommit = false;
      const phaseADeadline = Date.now() + 2200;
      while (Date.now() < phaseADeadline) {
        const stRes = await runHuma(["daemon", "status", "--json"], ctx);
        const stJson = JSON.parse(stRes.stdout);
        if (stJson.state?.totalCommits >= 1 && stJson.state?.pendingUpload === true) {
          sawPendingLocalCommit = true;
          break;
        }
        await Bun.sleep(150);
      }
      expect(sawPendingLocalCommit).toBe(true);

      // Immediately after Phase A, remote manifest MUST still be generation 1 (upload deferred!)
      const genDuringWait = JSON.parse(readFileSync(manifestPath, "utf-8")).generation;
      expect(genDuringWait).toBe(1);

      // Now wait for the 3s quiet/idle window to elapse and Phase B to auto-upload!
      let genAfterIdle = 1;
      const phaseBDeadline = Date.now() + 7000;
      while (Date.now() < phaseBDeadline) {
        genAfterIdle = JSON.parse(readFileSync(manifestPath, "utf-8")).generation;
        if (genAfterIdle >= 2) break;
        await Bun.sleep(200);
      }
      expect(genAfterIdle).toBeGreaterThanOrEqual(2);

      // Daemon state should reflect cleared pending upload and recorded lastUploadAt
      const afterUploadSt = JSON.parse(
        (await runHuma(["daemon", "status", "--json"], ctx)).stdout,
      );
      expect(afterUploadSt.state.pendingUpload).toBe(false);
      expect(afterUploadSt.state.pendingUploadCommits).toBe(0);
      expect(typeof afterUploadSt.state.lastUploadAt).toBe("string");
      expect(afterUploadSt.state.trackedSessionsCount).toBeGreaterThanOrEqual(1);
    } finally {
      const stopRes = await runHuma(["daemon", "stop", "--json"], ctx);
      expect(stopRes.exitCode).toBe(0);
    }
  }, 20_000);

  test("pause, resume, and sync-now control running daemon cleanly and sync-now falls back directly when stopped", async () => {
    const projectDir = createTempDir("huma-ctrl-proj-");
    const humaHome = createTempDir("huma-ctrl-home-");
    const { harnessHome, transcriptPath } = seedHarness(projectDir);
    const { binPath: rcloneBin, cloudRoot } = createMockRcloneBin();
    const ctx = { humaHome, harnessHome, cwd: projectDir, rcloneBin };
    const manifestPath = join(cloudRoot, "gdrive", "huma", "manifest.json");

    expect((await runHuma(["init", "--device-id", "mac-ctrl-test"], ctx)).exitCode).toBe(0);
    expect(
      (await runHuma(["remote", "add", "origin", "rclone://gdrive/huma", "--json"], ctx)).exitCode,
    ).toBe(0);
    expect((await runHuma(["sync", "--json"], ctx)).exitCode).toBe(0);
    expect(JSON.parse(readFileSync(manifestPath, "utf-8")).generation).toBe(1);

    try {
      // Start daemon with long idle threshold (60s) so auto-upload will not race with control tests
      const startRes = await runHuma(
        ["daemon", "start", "--interval", "1", "--idle-seconds", "60", "--json"],
        ctx,
      );
      expect(startRes.exitCode).toBe(0);
      await Bun.sleep(300);

      // 1. Pause daemon via CLI (control file + SIGUSR1)
      const pauseRes = await runHuma(["daemon", "pause", "--json"], ctx);
      expect(pauseRes.exitCode).toBe(0);
      const pauseJson = JSON.parse(pauseRes.stdout);
      expect(pauseJson.running).toBe(true);
      expect(pauseJson.paused).toBe(true);
      expect(pauseJson.state.phase).toBe("paused");

      const commitsBeforePausedWrite = pauseJson.state.totalCommits;

      // Append a new turn while paused -> daemon should NOT commit or upload automatically
      appendTurn(transcriptPath, 1, "Written while daemon is paused.");
      await Bun.sleep(1300);

      const statusWhilePaused = JSON.parse(
        (await runHuma(["daemon", "status", "--json"], ctx)).stdout,
      );
      expect(statusWhilePaused.state.paused).toBe(true);
      expect(statusWhilePaused.state.totalCommits).toBe(commitsBeforePausedWrite);
      expect(JSON.parse(readFileSync(manifestPath, "utf-8")).generation).toBe(1);

      // 2. Trigger `huma daemon sync-now` -> bypasses pause & 60s idle wait via SIGUSR1!
      const syncNowRes = await runHuma(["daemon", "sync-now", "--json"], ctx);
      expect(syncNowRes.exitCode).toBe(0);
      const syncNowJson = JSON.parse(syncNowRes.stdout);
      expect(syncNowJson.mode).toBe("daemon");
      expect(syncNowJson.completed).toBe(true);
      expect(syncNowJson.summary.committed).toBe(true);
      expect(syncNowJson.summary.pushed).toBe(true);
      expect(JSON.parse(readFileSync(manifestPath, "utf-8")).generation).toBe(2);

      // 3. Resume daemon
      const resumeRes = await runHuma(["daemon", "resume", "--json"], ctx);
      expect(resumeRes.exitCode).toBe(0);
      const resumeJson = JSON.parse(resumeRes.stdout);
      expect(resumeJson.paused).toBe(false);
      expect(resumeJson.state.paused).toBe(false);
      expect(resumeJson.state.phase).not.toBe("paused");
    } finally {
      expect((await runHuma(["daemon", "stop", "--json"], ctx)).exitCode).toBe(0);
    }

    // 4. With daemon stopped, `huma daemon sync-now` executes direct tick!
    appendTurn(transcriptPath, 2, "Written while daemon is stopped; direct sync-now catches it.");
    const directRes = await runHuma(["daemon", "sync-now", "--json"], ctx);
    expect(directRes.exitCode).toBe(0);
    const directJson = JSON.parse(directRes.stdout);
    expect(directJson.mode).toBe("direct");
    expect(directJson.completed).toBe(true);
    expect(directJson.summary.committed).toBe(true);
    expect(directJson.summary.pushed).toBe(true);
    expect(JSON.parse(readFileSync(manifestPath, "utf-8")).generation).toBe(3);
  }, 20_000);
});

describe("macOS LaunchAgent autostart (hermetic temp launchAgentsDir)", () => {
  test("generates valid XML, installs/inspects/uninstalls daemon plist without touching ~/Library/LaunchAgents", () => {
    const launchAgentsDir = createTempDir("huma-launch-agents-");
    const customHome = join(createTempDir("huma-custom-home-"), "my & <huma>");

    const xmlSample = generateLaunchAgentPlistXml({
      label: DAEMON_LAUNCH_AGENT_LABEL,
      programArguments: ["/usr/local/bin/huma", "--home", customHome, "daemon", "_run"],
      standardOutPath: join(customHome, "daemon.log"),
      standardErrorPath: join(customHome, "daemon.log"),
      environmentVariables: { HUMA_HOME: customHome },
      runAtLoad: true,
      keepAliveOnCrashOnly: true,
      throttleIntervalSeconds: 10,
      processType: "Background",
    });
    expect(xmlSample).toContain("my &amp; &lt;huma&gt;");
    expect(xmlSample).toContain("<key>SuccessfulExit</key>");

    // Install daemon plist into temp dir (never invokes launchctl!)
    const installed = installLaunchAgentAutostart({
      humaHome: customHome,
      launchAgentsDir,
      intervalMs: 20_000,
      idleSeconds: 45,
      remoteName: "origin",
      platform: "darwin",
    });

    expect(installed.launchctlInvoked).toBe(false);
    expect(installed.daemon.installed).toBe(true);
    expect(existsSync(installed.daemon.plistPath)).toBe(true);

    const daemonXml = readFileSync(installed.daemon.plistPath, "utf-8");
    expect(daemonXml).toContain(`<string>${DAEMON_LAUNCH_AGENT_LABEL}</string>`);
    expect(daemonXml).toContain("<string>--home</string>");
    expect(daemonXml).toContain("<string>--idle-seconds</string>");
    expect(daemonXml).toContain("<string>45</string>");
    expect(daemonXml).toContain("<string>--remote</string>");
    expect(daemonXml).toContain("<string>origin</string>");

    // Check status
    const status = getLaunchAgentAutostartStatus({
      launchAgentsDir,
      platform: "darwin",
    });
    expect(status.supported).toBe(true);
    expect(status.daemon.installed).toBe(true);
    expect(status.daemon.idleSeconds).toBe(45);

    // Formatters render cleanly in both en and zh-CN
    expect(formatAutostartStatusOutput(status, "en")).toContain("installed");
    expect(formatAutostartStatusOutput(status, "zh-CN")).toContain("已安装");

    // Uninstall removes daemon plist without calling launchctl
    const removed = uninstallLaunchAgentAutostart({
      launchAgentsDir,
      platform: "darwin",
    });
    expect(removed.launchctlInvoked).toBe(false);
    expect(removed.daemon.removed).toBe(true);
    expect(existsSync(installed.daemon.plistPath)).toBe(false);

    const afterStatus = getLaunchAgentAutostartStatus({
      launchAgentsDir,
      platform: "darwin",
    });
    expect(afterStatus.daemon.installed).toBe(false);
  });

  test("CLI `huma daemon autostart install --dry-run` works cleanly and rejects non-macOS when live", async () => {
    expect(() =>
      installLaunchAgentAutostart({ platform: "linux" }),
    ).toThrow(/only supported on macOS/i);

    const projectDir = createTempDir("huma-as-cli-proj-");
    const humaHome = createTempDir("huma-as-cli-home-");
    const harnessHome = createTempDir("huma-as-cli-harness-");

    const dryRes = await runHuma(
      ["daemon", "autostart", "install", "--idle-seconds", "90", "--dry-run", "--json"],
      { humaHome, harnessHome, cwd: projectDir },
    );
    expect(dryRes.exitCode).toBe(0);
    const json = JSON.parse(dryRes.stdout);
    expect(json.dryRun).toBe(true);
    expect(json.launchctlInvoked).toBe(false);
    expect(json.daemon.plistXml).toContain("<string>90</string>");
    expect(json.daemon.plistXml).toContain(DAEMON_LAUNCH_AGENT_LABEL);
  });
});

describe("Standalone macOS Menu Bar app (apps/menubar-macos) & CLI cleanup", () => {
  test("ships standalone app metadata, Swift source invariants, idle daemon formatting, and removes `huma bar`/`huma menubar` from CLI", async () => {
    expect(existsSync(MACOS_APP_PLIST)).toBe(true);
    expect(existsSync(MACOS_APP_SWIFT_MAIN)).toBe(true);
    expect(existsSync(MACOS_APP_ICON_GEN)).toBe(true);
    expect(existsSync(join(REPO_ROOT, "assets", "logo.png"))).toBe(true);
    expect(existsSync(join(REPO_ROOT, "assets", "logo-dark.png"))).toBe(true);

    const plistXml = readFileSync(MACOS_APP_PLIST, "utf-8");
    expect(plistXml).toContain("<string>dev.huma.menubar</string>");
    expect(plistXml).toContain("<string>Huma</string>");
    expect(plistXml).toContain("<key>LSUIElement</key>");
    expect(plistXml).toContain("<true/>");
    expect(plistXml).toContain("<string>13.0</string>");
    expect(plistXml).toContain("<key>NSHighResolutionCapable</key>");

    const swiftSource = readFileSync(MACOS_APP_SWIFT_MAIN, "utf-8");
    expect(swiftSource).toContain("runningApplications(withBundleIdentifier:");
    expect(swiftSource).toContain("DispatchGroup()");
    expect(swiftSource).toContain("Bundle.main.resourceURL");
    expect(swiftSource).toContain("buildSafeCheckoutCommand");
    expect(swiftSource).toContain("appleScriptStringEscape");
    expect(swiftSource).toContain("safeHttpsReleaseUrl");
    expect(swiftSource).toContain("buildStandaloneLaunchAgentPlistXml");
    expect(swiftSource).toContain("installBundledCliAtomically");
    expect(swiftSource).toContain("MenuBarIcon@2x.png");
    expect(swiftSource).toContain('"mount", "cloudflare"');
    expect(swiftSource).toContain("https://github.com/langchou/huma/releases/latest");

    const humaHome = createTempDir("huma-bar-removed-");
    const paths = createHumaPaths(humaHome);
    const daemonEn = formatDaemonStatusOutput(
      {
        running: true,
        stalePidCleaned: false,
        pid: 4242,
        logPath: paths.daemonLogPath,
        state: DaemonStateSchema.parse({
          status: "running",
          pid: 4242,
          startedAt: "2026-12-01T00:00:00Z",
          stoppedAt: null,
          intervalMs: 30_000,
          remoteName: "origin",
          autoPush: true,
          totalTicks: 3,
          totalCommits: 1,
          totalSyncs: 0,
          lastTickAt: "2026-12-01T00:01:00Z",
          lastSync: null,
          lastError: null,
          phase: "idle",
          paused: false,
          idleSeconds: 60,
          pendingUpload: true,
          pendingUploadCommits: 1,
          trackedSessionsCount: 4,
        }),
      },
      "en",
    );
    expect(daemonEn).toContain("Idle sync: 60s");
    expect(daemonEn).toContain("waiting for idle upload");
    expect(daemonEn).toContain("4 tracked");

    // Verify `huma bar` and `huma menubar` are cleanly removed from the CLI
    const projectDir = createTempDir("huma-bar-cli-proj-");
    const harnessHome = createTempDir("huma-bar-cli-harness-");
    const barRes = await runHuma(["bar", "status"], {
      humaHome,
      harnessHome,
      cwd: projectDir,
    });
    expect(barRes.exitCode).not.toBe(0);

    const menubarRes = await runHuma(["menubar", "status"], {
      humaHome,
      harnessHome,
      cwd: projectDir,
    });
    expect(menubarRes.exitCode).not.toBe(0);
  });

  test("passes Swift 5 and Swift 6 typechecks and executes compiled Swift security/CLI helpers on macOS (skipped on non-macOS)", () => {
    if (process.platform !== "darwin") {
      return;
    }
    const swiftc = resolveSwiftcBin();
    if (!swiftc) {
      return;
    }

    // 1. Verify strict Swift 5 and Swift 6 typechecks pass with zero warnings/errors
    const swiftSources = listMacOsAppSwiftFiles();
    expect(swiftSources.length).toBeGreaterThanOrEqual(2);
    for (const swiftVersion of ["5", "6"]) {
      const mainCheck = Bun.spawnSync(
        [
          swiftc,
          "-swift-version",
          swiftVersion,
          "-warnings-as-errors",
          "-typecheck",
          "-framework",
          "AppKit",
          "-framework",
          "CoreGraphics",
          ...swiftSources,
        ],
        { stdout: "pipe", stderr: "pipe" },
      );
      if (mainCheck.exitCode !== 0) {
        throw new Error(
          `Swift ${swiftVersion} typecheck failed:\n${mainCheck.stderr.toString()}`,
        );
      }
      expect(mainCheck.exitCode).toBe(0);

      const iconGenCheck = Bun.spawnSync(
        [
          swiftc,
          "-swift-version",
          swiftVersion,
          "-warnings-as-errors",
          "-typecheck",
          MACOS_APP_ICON_GEN,
        ],
        { stdout: "pipe", stderr: "pipe" },
      );
      expect(iconGenCheck.exitCode).toBe(0);
    }

    // 2. Extract and execute the exact Swift helper block to verify quoting, AppleScript escaping,
    // HTTPS URL checks, LaunchAgent XML escaping, CLI resolution priority, and atomic CLI installation
    const swiftSource = readFileSync(MACOS_APP_SWIFT_MAIN, "utf-8");
    const helpersStart = swiftSource.indexOf("// MARK: - Helpers");
    const controllerStart = swiftSource.indexOf("// MARK: - Menu Bar Controller");
    expect(helpersStart).toBeGreaterThan(0);
    expect(controllerStart).toBeGreaterThan(helpersStart);

    const helperSlice = swiftSource.slice(helpersStart, controllerStart);
    const harnessDir = createTempDir("huma-app-swift-helpers-");
    const harnessSrc = join(harnessDir, "main.swift");
    const harnessBin = join(harnessDir, "check-helpers");
    writeFileSync(
      harnessSrc,
      `import Foundation
import Darwin

${helperSlice}

func assertEq(_ actual: String?, _ expected: String?, _ label: String) {
    if actual != expected {
        fputs("FAIL \\(label): expected \\(String(describing: expected)), got \\(String(describing: actual))\\n", stderr)
        exit(1)
    }
}

func assertTrue(_ cond: Bool, _ label: String) {
    if !cond {
        fputs("FAIL \\(label)\\n", stderr)
        exit(1)
    }
}

// Shell checkout command safety
assertEq(buildSafeCheckoutCommand(slug: "my-session_1.0", sourceHarness: "codex"), "huma checkout my-session_1.0", "safe bare slug")
assertEq(buildSafeCheckoutCommand(slug: "my-session_1.0", sourceHarness: "antigravity"), "huma checkout my-session_1.0 --mode native", "safe antigravity slug")
assertEq(buildSafeCheckoutCommand(slug: "bad$(id)\\nwhoami", sourceHarness: "codex"), "huma checkout 'bad$(id)whoami'", "metachar + newline")
assertEq(buildSafeCheckoutCommand(slug: "a'b; rm -rf /", sourceHarness: "codex"), "huma checkout 'a'\\\\''b; rm -rf /'", "single quote + semicolon")
assertEq(buildSafeCheckoutCommand(slug: "-evil", sourceHarness: "codex"), "huma checkout -- '-evil'", "leading dash codex")
assertEq(buildSafeCheckoutCommand(slug: "--force-flag", sourceHarness: "antigravity"), "huma checkout --mode native -- '--force-flag'", "leading dash antigravity")
assertEq(buildSafeCheckoutCommand(slug: "\\r\\n\\t", sourceHarness: "codex"), nil, "control-only slug rejected")

// AppleScript escaping
let escapedApple = appleScriptStringEscape("foo\\"bar\\\\baz\\nrm -rf /\\r")
assertEq(escapedApple, "foo\\\\\\"bar\\\\\\\\bazrm -rf /", "applescript escape strips CR/LF")

// Release URL HTTPS validation
assertEq(safeHttpsReleaseUrl("https://github.com/langchou/huma/releases/tag/v0.3.0")?.absoluteString, "https://github.com/langchou/huma/releases/tag/v0.3.0", "valid https")
assertEq(safeHttpsReleaseUrl("file:///etc/passwd")?.absoluteString, nil, "reject file://")
assertEq(safeHttpsReleaseUrl("http://example.com/update")?.absoluteString, nil, "reject http://")
assertEq(safeHttpsReleaseUrl("javascript:alert(1)")?.absoluteString, nil, "reject javascript:")
assertEq(safeHttpsReleaseUrl("https://")?.absoluteString, nil, "reject empty host")

// Bundled CLI resolution priority: 1) HUMA_BIN, 2) ~/.local/bin, 3) /usr/local/bin, 4) /opt/homebrew/bin, 5) bundled
let fakeHome = "/Users/tester"
let fakeBundled = "/Applications/Huma.app/Contents/Resources/bin/huma"
assertEq(
    resolveHumaBinPath(explicitBin: "/custom/huma", homeDir: fakeHome, bundledPath: fakeBundled, isExecutable: { _ in true }),
    "/custom/huma",
    "explicit HUMA_BIN wins"
)
assertEq(
    resolveHumaBinPath(explicitBin: nil, homeDir: fakeHome, bundledPath: fakeBundled, isExecutable: { $0 == "/Users/tester/.local/bin/huma" || $0 == fakeBundled }),
    "/Users/tester/.local/bin/huma",
    "~/.local/bin/huma beats bundled"
)
assertEq(
    resolveHumaBinPath(explicitBin: nil, homeDir: fakeHome, bundledPath: fakeBundled, isExecutable: { $0 == "/opt/homebrew/bin/huma" || $0 == fakeBundled }),
    "/opt/homebrew/bin/huma",
    "/opt/homebrew/bin/huma beats bundled"
)
assertEq(
    resolveHumaBinPath(explicitBin: nil, homeDir: fakeHome, bundledPath: fakeBundled, isExecutable: { $0 == fakeBundled }),
    fakeBundled,
    "falls back to bundled CLI inside .app"
)

// Version parsing & comparison
assertEq(parseVersionOutput("0.2.4\\n"), "0.2.4", "parse bare semver")
assertEq(parseVersionOutput("huma v0.3.0\\n"), "0.3.0", "parse prefixed semver")
assertTrue(isVersionNewer("0.2.5", than: "0.2.4"), "0.2.5 > 0.2.4")
assertTrue(!isVersionNewer("0.2.4", than: "0.2.4"), "0.2.4 == 0.2.4")

// Self-contained LaunchAgent XML escaping
let plistXml = buildStandaloneLaunchAgentPlistXml(
    label: "dev.huma.menubar",
    executablePath: "/Applications/Huma & Co/Huma.app/Contents/MacOS/Huma",
    extraArguments: ["--home", "/tmp/a<b&c"],
    environmentVariables: ["HUMA_HOME": "/tmp/a<b&c"],
    logPath: "/tmp/huma.log"
)
assertTrue(plistXml.contains("<string>dev.huma.menubar</string>"), "plist label")
assertTrue(plistXml.contains("/Applications/Huma &amp; Co/Huma.app/Contents/MacOS/Huma"), "plist escaped executable")
assertTrue(plistXml.contains("/tmp/a&lt;b&amp;c"), "plist escaped arg")
assertTrue(plistXml.contains("<key>SuccessfulExit</key>"), "plist SuccessfulExit")

// Atomic CLI installation rejects symlink dir & safely replaces planted symlink without clobbering target
let fm = FileManager.default
let tmpRoot = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("huma-cli-install-test-\\(UUID().uuidString)")
try fm.createDirectory(at: tmpRoot, withIntermediateDirectories: true)
defer { try? fm.removeItem(at: tmpRoot) }

let fakeSrc = tmpRoot.appendingPathComponent("bundled-huma")
try Data("#!/bin/sh\\necho 0.2.5\\n".utf8).write(to: fakeSrc)
try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: fakeSrc.path)

// Symlinked target directory must be rejected
let realDir = tmpRoot.appendingPathComponent("real-dir")
try fm.createDirectory(at: realDir, withIntermediateDirectories: true)
let symDir = tmpRoot.appendingPathComponent("sym-dir")
try fm.createSymbolicLink(atPath: symDir.path, withDestinationPath: realDir.path)
var rejectedSymDir = false
do {
    try installBundledCliAtomically(from: fakeSrc.path, to: symDir.appendingPathComponent("huma").path)
} catch {
    rejectedSymDir = true
}
assertTrue(rejectedSymDir, "symlink target dir rejected")

// Planted symlink at target path must be atomically replaced without clobbering sentinel
let safeDir = tmpRoot.appendingPathComponent("local-bin")
try fm.createDirectory(at: safeDir, withIntermediateDirectories: true)
let sentinel = tmpRoot.appendingPathComponent("sentinel.txt")
try Data("KEEP_ME".utf8).write(to: sentinel)
let targetCli = safeDir.appendingPathComponent("huma")
try fm.createSymbolicLink(atPath: targetCli.path, withDestinationPath: sentinel.path)

try installBundledCliAtomically(from: fakeSrc.path, to: targetCli.path)
let sentinelAfter = try String(contentsOf: sentinel, encoding: .utf8)
assertEq(sentinelAfter, "KEEP_ME", "sentinel untouched after atomic install")
var targetStat = stat()
assertTrue(lstat(targetCli.path, &targetStat) == 0 && (targetStat.st_mode & S_IFMT) == S_IFREG, "installed CLI is regular file")
assertTrue(fm.isExecutableFile(atPath: targetCli.path), "installed CLI is executable")

print("ALL_SWIFT_HELPERS_OK")
`,
      "utf-8",
    );

    const buildRes = Bun.spawnSync([swiftc, "-swift-version", "6", harnessSrc, "-o", harnessBin], {
      stdout: "pipe",
      stderr: "pipe",
    });
    if (buildRes.exitCode !== 0) {
      throw new Error(`Swift helper harness compile failed:\n${buildRes.stderr.toString()}`);
    }
    expect(buildRes.exitCode).toBe(0);

    const runRes = Bun.spawnSync([harnessBin], { stdout: "pipe", stderr: "pipe" });
    if (runRes.exitCode !== 0) {
      throw new Error(`Swift helper harness run failed:\n${runRes.stderr.toString()}`);
    }
    expect(runRes.exitCode).toBe(0);
    expect(runRes.stdout.toString().trim()).toBe("ALL_SWIFT_HELPERS_OK");
  }, 30_000);
});
