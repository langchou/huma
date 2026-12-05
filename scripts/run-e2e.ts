import { existsSync } from "node:fs";
import { resolve } from "node:path";
import type { DesktopE2EReport } from "../apps/desktop/e2e/desktop-e2e.ts";

interface RustSuiteSpec {
  id: string;
  label: string;
  packageName: string;
  cargoArgs: string[];
  minExpectedTests: number;
}

interface RustSuiteResult {
  id: string;
  label: string;
  passed: boolean;
  testsPassed: number;
  testsFailed: number;
  testsIgnored: number;
  durationMs: number;
  usedOffline: boolean;
  error?: string;
}

interface UnifiedE2EReport {
  ok: boolean;
  totalDurationMs: number;
  mode: "full" | "ui-only" | "rust-only";
  uiBuildMs: number | null;
  ui: DesktopE2EReport | null;
  rust: {
    ok: boolean;
    totalDurationMs: number;
    totalTestsPassed: number;
    totalTestsFailed: number;
    suites: RustSuiteResult[];
  } | null;
}

const REPO_ROOT = resolve(import.meta.dir, "..");
const DESKTOP_DIR = resolve(REPO_ROOT, "apps/desktop");
const DIST_INDEX = resolve(DESKTOP_DIR, "dist/index.html");

const RUST_E2E_SUITES: readonly RustSuiteSpec[] = [
  {
    id: "mode-a-hpak-hydration",
    label: "Mode A Batch .hpak Hydration & Vault Singleflight",
    packageName: "huma-storage",
    cargoArgs: ["test", "-p", "huma-storage", "--lib", "mode_a::engine::tests::"],
    minExpectedTests: 4,
  },
  {
    id: "mode-a-batch-pull",
    label: "Mode A Batch WAL/Packfile Pull & rclone Concurrency",
    packageName: "huma-storage",
    cargoArgs: ["test", "-p", "huma-storage", "--test", "batch_pull"],
    minExpectedTests: 4,
  },
  {
    id: "antigravity-native-mirror",
    label: "Antigravity Native Mirror project_id Remap, Proto Reconciler & Wire Codec",
    packageName: "huma-adapters",
    cargoArgs: ["test", "-p", "huma-adapters", "--lib", "antigravity::"],
    minExpectedTests: 4,
  },
  {
    id: "desktop-auto-mirror-and-compat",
    label: "Desktop Auto-Mirror (RC1–RC5), LS-Exit Watcher, Echo/Overwrite Guard & Legacy Compat",
    packageName: "huma-desktop",
    cargoArgs: [
      "test",
      "-p",
      "huma-desktop",
      "--lib",
      "--",
      "auto_mirror_",
      "ingest_rc3_",
      "sync_service_triggers_auto_mirror_",
      "resolve_dlp_policy_rc5_",
      "legacy_huma_server_config_",
      "end_to_end_pull_tracks_remote_sessions_",
    ],
    minExpectedTests: 14,
  },
];

function cleanProxyEnv(): Record<string, string> {
  const env: Record<string, string> = {};
  const blocked = new Set([
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
  ]);
  for (const [k, v] of Object.entries(process.env)) {
    if (v !== undefined && !blocked.has(k)) {
      env[k] = v;
    }
  }
  return env;
}

function parseCargoTestCounts(output: string): {
  passed: number;
  failed: number;
  ignored: number;
  matchedSummary: boolean;
} {
  let passed = 0;
  let failed = 0;
  let ignored = 0;
  let matchedSummary = false;

  const re = /test result:\s+\w+\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;\s+(\d+)\s+ignored;/g;
  for (const match of output.matchAll(re)) {
    matchedSummary = true;
    passed += Number(match[1]);
    failed += Number(match[2]);
    ignored += Number(match[3]);
  }
  return { passed, failed, ignored, matchedSummary };
}

function isOfflineCacheMissError(stderr: string): boolean {
  return (
    /failed to load source for dependency|no matching package named|can't access crates\.io|attempting to make an HTTP request, but --offline was specified|requires internet access/i.test(
      stderr,
    )
  );
}

async function runCargoSuite(spec: RustSuiteSpec): Promise<RustSuiteResult> {
  const t0 = performance.now();
  const env = cleanProxyEnv();

  const invokeCargo = (offline: boolean) => {
    const args = ["cargo", spec.cargoArgs[0], ...(offline ? ["--offline"] : []), ...spec.cargoArgs.slice(1)];
    return Bun.spawnSync(args, {
      cwd: REPO_ROOT,
      env,
      stdout: "pipe",
      stderr: "pipe",
    });
  };

  let usedOffline = true;
  let proc = invokeCargo(true);
  if (proc.exitCode !== 0 && isOfflineCacheMissError(proc.stderr.toString())) {
    usedOffline = false;
    proc = invokeCargo(false);
  }

  const durationMs = Math.round((performance.now() - t0) * 10) / 10;
  const stdout = proc.stdout.toString();
  const stderr = proc.stderr.toString();
  const counts = parseCargoTestCounts(stdout);

  if (proc.exitCode !== 0) {
    const snippet = (stderr.trim() || stdout.trim()).split("\n").slice(-20).join("\n");
    return {
      id: spec.id,
      label: spec.label,
      passed: false,
      testsPassed: counts.passed,
      testsFailed: Math.max(1, counts.failed),
      testsIgnored: counts.ignored,
      durationMs,
      usedOffline,
      error: `cargo test exited with code ${proc.exitCode}:\n${snippet}`,
    };
  }

  if (!counts.matchedSummary || counts.passed < spec.minExpectedTests || counts.failed > 0) {
    return {
      id: spec.id,
      label: spec.label,
      passed: false,
      testsPassed: counts.passed,
      testsFailed: counts.failed,
      testsIgnored: counts.ignored,
      durationMs,
      usedOffline,
      error: `Expected >=${spec.minExpectedTests} passing tests, got passed=${counts.passed}, failed=${counts.failed}`,
    };
  }

  return {
    id: spec.id,
    label: spec.label,
    passed: true,
    testsPassed: counts.passed,
    testsFailed: counts.failed,
    testsIgnored: counts.ignored,
    durationMs,
    usedOffline,
  };
}

function buildDesktopBundle(): number {
  const t0 = performance.now();
  const proc = Bun.spawnSync(["bun", "run", "build"], {
    cwd: DESKTOP_DIR,
    stdout: "pipe",
    stderr: "pipe",
  });
  if (proc.exitCode !== 0) {
    throw new Error(
      `Desktop frontend build failed (exit ${proc.exitCode}):\n${proc.stderr.toString() || proc.stdout.toString()}`,
    );
  }
  return Math.round((performance.now() - t0) * 10) / 10;
}

function runUiE2E(): DesktopE2EReport {
  const proc = Bun.spawnSync(
    ["bun", "run", resolve(DESKTOP_DIR, "e2e/desktop-e2e.ts"), "--skip-build", "--json"],
    {
      cwd: REPO_ROOT,
      env: cleanProxyEnv(),
      stdout: "pipe",
      stderr: "pipe",
    },
  );

  const stdout = proc.stdout.toString().trim();
  const stderr = proc.stderr.toString().trim();

  if (!stdout) {
    throw new Error(`UI E2E produced no output (exit ${proc.exitCode}). Stderr:\n${stderr}`);
  }

  let parsed: DesktopE2EReport & { error?: string };
  try {
    parsed = JSON.parse(stdout) as DesktopE2EReport & { error?: string };
  } catch (err) {
    throw new Error(
      `Failed to parse UI E2E JSON output (${String(err)}). Raw stdout:\n${stdout.slice(-1500)}\nStderr:\n${stderr.slice(-1500)}`,
    );
  }

  if (!Array.isArray(parsed.checks)) {
    throw new Error(`UI E2E fatal error: ${parsed.error || stdout}`);
  }
  return parsed;
}

function printHumanSummary(report: UnifiedE2EReport): void {
  console.log("\n======================================================================");
  console.log("  HUMA DESKTOP — FUNCTIONAL + PERFORMANCE E2E VERIFICATION REPORT");
  console.log("======================================================================");

  if (report.ui) {
    const uiPassed = report.ui.checks.filter((c) => c.passed).length;
    const uiTotal = report.ui.checks.length;
    const buildNote = report.uiBuildMs !== null ? ` (build ${report.uiBuildMs}ms)` : " (skip-build)";
    console.log(`\n[Stage 1] Headless Chrome UI E2E: ${uiPassed}/${uiTotal} passed in ${report.ui.totalDurationMs}ms${buildNote}`);
    for (const c of report.ui.checks) {
      const tag = c.passed ? "PASS" : "FAIL";
      const info = c.passed ? (c.detail ? ` — ${c.detail}` : "") : ` — ${c.error}`;
      console.log(`  [${tag}] ${c.name} (${c.durationMs}ms)${info}`);
    }

    const m = report.ui.metrics;
    const switches = Object.entries(m.viewSwitchMs)
      .map(([k, v]) => `${k}=${v}ms`)
      .join(", ");
    console.log("\n  Key UI Performance & Stability Metrics:");
    console.log(`    Boot to interactive : ${m.bootMs}ms (budget <3000ms)`);
    console.log(`    View switches       : ${switches || "n/a"} (budget <500ms each)`);
    if (m.wheelStress) {
      const w = m.wheelStress;
      console.log(
        `    850-row wheel p95   : ${w.rafP95Ms}ms (p50=${w.rafP50Ms}ms, max=${w.rafMaxMs}ms, budget <32ms)`,
      );
      console.log(
        `    Virtualizer bounds  : maxDom=${w.maxDomItems} (<=48), minVisibleRows=${w.minVisibleRows} (>=4), blankFrames=${w.blankFrames}`,
      );
      console.log(
        `    Scroll invariants   : scrollHeightDelta=${w.scrollHeightDelta}px, runaway=${w.postWheelRunawayEvents}, detailMutations=${w.detailMutationsDuringScroll}, rowBackdropFilter=${w.rowBackdropFilterCount}`,
      );
    }
    console.log(
      `    Runtime errors      : consoleErrors=${m.consoleErrors.length}, pageErrors=${m.pageErrors.length}`,
    );
  }

  if (report.rust) {
    const suitesPassed = report.rust.suites.filter((s) => s.passed).length;
    console.log(
      `\n[Stage 2] Rust Backend E2E: ${suitesPassed}/${report.rust.suites.length} suites (${report.rust.totalTestsPassed} tests passed, ${report.rust.totalTestsFailed} failed) in ${report.rust.totalDurationMs}ms`,
    );
    for (const s of report.rust.suites) {
      const tag = s.passed ? "PASS" : "FAIL";
      const offlineTag = s.usedOffline ? "offline" : "online";
      const detail = s.passed
        ? ` — ${s.testsPassed} passed (${offlineTag})`
        : ` — ${s.error}`;
      console.log(`  [${tag}] ${s.label} (${s.durationMs}ms)${detail}`);
    }
  }

  console.log("\n----------------------------------------------------------------------");
  console.log(
    `  VERDICT: ${report.ok ? "ALL GATES PASSED" : "E2E GATE FAILED"} (${report.totalDurationMs}ms total, mode=${report.mode})`,
  );
  console.log("----------------------------------------------------------------------\n");
}

function printHelp(): void {
  console.log(`Usage: bun run scripts/run-e2e.ts [options]

Options:
  --ui-only      Run only Stage 1 (Headless Chrome Functional + Performance UI E2E)
  --rust-only    Run only Stage 2 (Targeted Rust Backend E2E tests)
  --skip-build   Skip \`bun run build\` in apps/desktop if dist/index.html already exists
  --json         Print full structured JSON report to stdout
  -h, --help     Show this help message
`);
}

async function main(): Promise<void> {
  const argv = new Set(process.argv.slice(2));
  if (argv.has("-h") || argv.has("--help")) {
    printHelp();
    process.exit(0);
  }

  const uiOnly = argv.has("--ui-only");
  const rustOnly = argv.has("--rust-only");
  if (uiOnly && rustOnly) {
    console.error("Cannot pass both --ui-only and --rust-only.");
    process.exit(1);
  }
  const skipBuild = argv.has("--skip-build");
  const jsonOutput = argv.has("--json");
  const mode: UnifiedE2EReport["mode"] = uiOnly ? "ui-only" : rustOnly ? "rust-only" : "full";

  const totalStart = performance.now();
  let uiBuildMs: number | null = null;
  let uiReport: DesktopE2EReport | null = null;
  let rustReport: UnifiedE2EReport["rust"] = null;

  if (!rustOnly) {
    if (!skipBuild || !existsSync(DIST_INDEX)) {
      if (!jsonOutput) console.log("[E2E] Building apps/desktop production bundle...");
      uiBuildMs = buildDesktopBundle();
    }
    if (!jsonOutput) console.log("[E2E] Running Stage 1: Headless Chrome Functional & Performance UI E2E...");
    uiReport = runUiE2E();
  }

  if (!uiOnly) {
    if (!jsonOutput) console.log("[E2E] Running Stage 2: Rust Backend E2E suites...");
    const rustStart = performance.now();
    const suites: RustSuiteResult[] = [];
    for (const spec of RUST_E2E_SUITES) {
      if (!jsonOutput) console.log(`  -> ${spec.label}...`);
      const res = await runCargoSuite(spec);
      suites.push(res);
    }
    const rustDurationMs = Math.round((performance.now() - rustStart) * 10) / 10;
    const totalTestsPassed = suites.reduce((acc, s) => acc + s.testsPassed, 0);
    const totalTestsFailed = suites.reduce((acc, s) => acc + s.testsFailed, 0);
    rustReport = {
      ok: suites.every((s) => s.passed),
      totalDurationMs: rustDurationMs,
      totalTestsPassed,
      totalTestsFailed,
      suites,
    };
  }

  const totalDurationMs = Math.round((performance.now() - totalStart) * 10) / 10;
  const ok = (uiReport ? uiReport.ok : true) && (rustReport ? rustReport.ok : true);

  const report: UnifiedE2EReport = {
    ok,
    totalDurationMs,
    mode,
    uiBuildMs,
    ui: uiReport,
    rust: rustReport,
  };

  if (jsonOutput) {
    console.log(JSON.stringify(report, null, 2));
  } else {
    printHumanSummary(report);
  }

  process.exit(ok ? 0 : 1);
}

await main();
