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
import {
  assertSafeRemovalPath,
  buildUninstallPlan,
  executeUninstall,
} from "../src/uninstall.ts";

const CLI_ENTRY = resolve(import.meta.dir, "../src/index.ts");
const UNINSTALL_SH = resolve(import.meta.dir, "../../../scripts/uninstall.sh");
const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

interface FakeInstallFixture {
  homeDir: string;
  humaHome: string;
  cliInHumaBin: string;
  cliInLocalBin: string;
  otherBin: string;
  daemonPlist: string;
  desktopPlist: string;
  desktopApp: string;
  desktopCache: string;
  desktopWebKit: string;
  desktopPrefs: string;
  legacyCache: string;
  dataMarker: string;
}

function seedFakeMacInstall(): FakeInstallFixture {
  const homeDir = createTempDir("huma-uninstall-home-");
  const humaHome = join(homeDir, ".huma");
  const cliInHumaBin = join(humaHome, "bin", "huma");
  const cliInLocalBin = join(homeDir, ".local", "bin", "huma");
  const otherBin = join(homeDir, ".local", "bin", "bun");
  const laDir = join(homeDir, "Library", "LaunchAgents");
  const daemonPlist = join(laDir, "dev.huma.daemon.plist");
  const desktopPlist = join(laDir, "dev.huma.menubar.plist");
  const desktopApp = join(homeDir, "Applications", "Huma.app");
  const desktopCache = join(homeDir, "Library", "Caches", "dev.huma.menubar");
  const desktopWebKit = join(homeDir, "Library", "WebKit", "dev.huma.menubar");
  const desktopPrefs = join(homeDir, "Library", "Preferences", "dev.huma.menubar.plist");
  const legacyCache = join(homeDir, "Library", "Caches", "io.huma.app");
  const dataMarker = join(humaHome, "config.json");

  mkdirSync(join(humaHome, "bin"), { recursive: true });
  mkdirSync(join(homeDir, ".local", "bin"), { recursive: true });
  mkdirSync(laDir, { recursive: true });
  mkdirSync(join(desktopApp, "Contents", "MacOS"), { recursive: true });
  mkdirSync(desktopCache, { recursive: true });
  mkdirSync(desktopWebKit, { recursive: true });
  mkdirSync(join(homeDir, "Library", "Preferences"), { recursive: true });
  mkdirSync(legacyCache, { recursive: true });

  writeFileSync(cliInHumaBin, "#!/bin/sh\necho huma\n", "utf-8");
  chmodSync(cliInHumaBin, 0o755);
  writeFileSync(cliInLocalBin, "#!/bin/sh\necho huma\n", "utf-8");
  chmodSync(cliInLocalBin, 0o755);
  writeFileSync(otherBin, "#!/bin/sh\necho bun\n", "utf-8");
  chmodSync(otherBin, 0o755);

  writeFileSync(daemonPlist, "<plist/>", "utf-8");
  writeFileSync(desktopPlist, "<plist/>", "utf-8");
  writeFileSync(join(desktopApp, "Contents", "MacOS", "Huma"), "bin", "utf-8");
  writeFileSync(join(desktopCache, "cache.dat"), "cache", "utf-8");
  writeFileSync(join(desktopWebKit, "wk.dat"), "wk", "utf-8");
  writeFileSync(desktopPrefs, "prefs", "utf-8");
  writeFileSync(join(legacyCache, "old.dat"), "old", "utf-8");
  writeFileSync(dataMarker, '{"deviceId":"test-dev"}\n', "utf-8");

  return {
    homeDir,
    humaHome,
    cliInHumaBin,
    cliInLocalBin,
    otherBin,
    daemonPlist,
    desktopPlist,
    desktopApp,
    desktopCache,
    desktopWebKit,
    desktopPrefs,
    legacyCache,
    dataMarker,
  };
}

describe("huma uninstall core safety guards & execution", () => {
  test("assertSafeRemovalPath strictly refuses /, $HOME, ancestors, system roots, TCC folders, non-huma CLI, and non-.app bundles", () => {
    const fakeHome = "/Users/tester";

    expect(() =>
      assertSafeRemovalPath("/", "data", { homeDir: fakeHome, platform: "darwin" }),
    ).toThrow(/root/i);
    expect(() =>
      assertSafeRemovalPath(fakeHome, "data", { homeDir: fakeHome, platform: "darwin" }),
    ).toThrow(/home directory/i);
    expect(() =>
      assertSafeRemovalPath("/Users", "data", { homeDir: fakeHome, platform: "darwin" }),
    ).toThrow(/ancestor|system/i);
    expect(() =>
      assertSafeRemovalPath("/Applications", "app", { homeDir: fakeHome, platform: "darwin" }),
    ).toThrow(/system/i);
    expect(() =>
      assertSafeRemovalPath("/Users/tester/Documents/Huma", "data", {
        homeDir: fakeHome,
        platform: "darwin",
      }),
    ).toThrow(/TCC/i);
    expect(() =>
      assertSafeRemovalPath("/Users/tester/.local/bin/bun", "cli", {
        homeDir: fakeHome,
        platform: "darwin",
      }),
    ).toThrow(/non-huma/i);
    expect(() =>
      assertSafeRemovalPath("/Applications/NotAnApp", "app", {
        homeDir: fakeHome,
        platform: "darwin",
      }),
    ).toThrow(/non-\.app/i);

    // Valid allowlisted paths pass cleanly
    expect(
      assertSafeRemovalPath("/Users/tester/.huma", "data", {
        homeDir: fakeHome,
        platform: "darwin",
      }),
    ).toBe("/Users/tester/.huma");
    expect(
      assertSafeRemovalPath("/Users/tester/.local/bin/huma", "cli", {
        homeDir: fakeHome,
        platform: "darwin",
      }),
    ).toBe("/Users/tester/.local/bin/huma");
    expect(
      assertSafeRemovalPath("/Applications/Huma.app", "app", {
        homeDir: fakeHome,
        platform: "darwin",
      }),
    ).toBe("/Applications/Huma.app");

    // buildUninstallPlan rejects conflicting --cli-only + --desktop-only AND dangerous purge target
    expect(() =>
      buildUninstallPlan({ cliOnly: true, desktopOnly: true, homeDir: fakeHome, platform: "darwin" }),
    ).toThrow(/conflicting/i);
    expect(() =>
      buildUninstallPlan({ purge: true, humaHome: "/", homeDir: fakeHome, platform: "darwin" }),
    ).toThrow(/root/i);
    expect(() =>
      buildUninstallPlan({ purge: true, humaHome: fakeHome, homeDir: fakeHome, platform: "darwin" }),
    ).toThrow(/home directory/i);
  });

  test("dry-run previews all existing items without modifying a single file", async () => {
    const fx = seedFakeMacInstall();
    const res = await executeUninstall({
      homeDir: fx.homeDir,
      humaHome: fx.humaHome,
      platform: "darwin",
      dryRun: true,
      skipSystemCalls: true,
    });

    expect(res.dryRun).toBe(true);
    expect(res.dataPreserved).toBe(true);
    expect(res.removed).toHaveLength(0);
    expect(res.errors).toHaveLength(0);
    expect(res.planned.some((i) => i.kind === "cli" && i.exists)).toBe(true);
    expect(res.planned.some((i) => i.kind === "app" && i.exists)).toBe(true);
    expect(res.planned.some((i) => i.kind === "data")).toBe(false);

    // Every seeded file must remain untouched
    expect(existsSync(fx.cliInHumaBin)).toBe(true);
    expect(existsSync(fx.cliInLocalBin)).toBe(true);
    expect(existsSync(fx.desktopApp)).toBe(true);
    expect(existsSync(fx.dataMarker)).toBe(true);
  });

  test("--cli-only removes only CLI binaries and daemon LaunchAgent while preserving Desktop app, caches, ~/.huma/, and other binaries", async () => {
    const fx = seedFakeMacInstall();
    const res = await executeUninstall({
      homeDir: fx.homeDir,
      humaHome: fx.humaHome,
      platform: "darwin",
      cliOnly: true,
      skipSystemCalls: true,
    });

    expect(res.mode).toBe("cli-only");
    expect(res.dataPreserved).toBe(true);
    expect(res.errors).toHaveLength(0);

    expect(existsSync(fx.cliInHumaBin)).toBe(false);
    expect(existsSync(fx.cliInLocalBin)).toBe(false);
    expect(existsSync(fx.daemonPlist)).toBe(false);

    // Must preserve Desktop app, desktop autostart, caches, ~/.huma/, and non-huma binaries!
    expect(existsSync(fx.otherBin)).toBe(true);
    expect(existsSync(fx.desktopApp)).toBe(true);
    expect(existsSync(fx.desktopPlist)).toBe(true);
    expect(existsSync(fx.desktopCache)).toBe(true);
    expect(existsSync(fx.dataMarker)).toBe(true);
  });

  test("--desktop-only removes Desktop app, caches, and desktop LaunchAgent while preserving CLI binaries and ~/.huma/", async () => {
    const fx = seedFakeMacInstall();
    const res = await executeUninstall({
      homeDir: fx.homeDir,
      humaHome: fx.humaHome,
      platform: "darwin",
      desktopOnly: true,
      skipSystemCalls: true,
    });

    expect(res.mode).toBe("desktop-only");
    expect(res.dataPreserved).toBe(true);
    expect(res.errors).toHaveLength(0);

    expect(existsSync(fx.desktopApp)).toBe(false);
    expect(existsSync(fx.desktopPlist)).toBe(false);
    expect(existsSync(fx.desktopCache)).toBe(false);
    expect(existsSync(fx.desktopWebKit)).toBe(false);
    expect(existsSync(fx.desktopPrefs)).toBe(false);
    expect(existsSync(fx.legacyCache)).toBe(false);

    // Must preserve CLI binaries, daemon plist, and ~/.huma/!
    expect(existsSync(fx.cliInHumaBin)).toBe(true);
    expect(existsSync(fx.cliInLocalBin)).toBe(true);
    expect(existsSync(fx.daemonPlist)).toBe(true);
    expect(existsSync(fx.dataMarker)).toBe(true);
  });

  test("default full uninstall preserves ~/.huma/ while --purge removes ~/.huma/ cleanly", async () => {
    const fx1 = seedFakeMacInstall();
    const keepData = await executeUninstall({
      homeDir: fx1.homeDir,
      humaHome: fx1.humaHome,
      platform: "darwin",
      skipSystemCalls: true,
    });
    expect(keepData.dataPreserved).toBe(true);
    expect(keepData.errors).toHaveLength(0);
    expect(existsSync(fx1.cliInLocalBin)).toBe(false);
    expect(existsSync(fx1.desktopApp)).toBe(false);
    expect(existsSync(fx1.dataMarker)).toBe(true);
    expect(existsSync(fx1.otherBin)).toBe(true);

    const fx2 = seedFakeMacInstall();
    const purged = await executeUninstall({
      homeDir: fx2.homeDir,
      humaHome: fx2.humaHome,
      platform: "darwin",
      purge: true,
      skipSystemCalls: true,
    });
    expect(purged.purge).toBe(true);
    expect(purged.dataPreserved).toBe(false);
    expect(purged.errors).toHaveLength(0);
    expect(existsSync(fx2.humaHome)).toBe(false);
    expect(existsSync(fx2.desktopApp)).toBe(false);
    expect(existsSync(fx2.otherBin)).toBe(true);
  });
});

describe("huma uninstall CLI & scripts/uninstall.sh end-to-end", () => {
  test("CLI requires --yes in non-TTY mode, supports --dry-run --json, preserves data by default, and supports --purge --yes --json", async () => {
    const fx = seedFakeMacInstall();
    const baseEnv = {
      ...process.env,
      HOME: fx.homeDir,
      HUMA_HOME: fx.humaHome,
      HUMA_NO_UPDATE_CHECK: "1",
      HUMA_UNINSTALL_SKIP_SYSTEM_CALLS: "1",
      NO_COLOR: "1",
    };

    const runCli = async (args: string[]) => {
      const proc = Bun.spawn(["bun", "run", CLI_ENTRY, "--home", fx.humaHome, ...args], {
        cwd: fx.homeDir,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
        env: baseEnv,
      });
      const [stdout, stderr, exitCode] = await Promise.all([
        new Response(proc.stdout).text(),
        new Response(proc.stderr).text(),
        proc.exited,
      ]);
      return { exitCode, stdout, stderr };
    };

    // 1. Non-TTY without --yes or --dry-run fails safely without deleting anything
    const refused = await runCli(["uninstall"]);
    expect(refused.exitCode).not.toBe(0);
    expect(refused.stderr).toMatch(/--yes/);
    expect(existsSync(fx.cliInLocalBin)).toBe(true);

    // 2. --dry-run --json returns clean JSON without modifying files
    const dry = await runCli(["uninstall", "--dry-run", "--json"]);
    expect(dry.exitCode).toBe(0);
    const dryJson = JSON.parse(dry.stdout) as { dryRun: boolean; dataPreserved: boolean; planned: unknown[] };
    expect(dryJson.dryRun).toBe(true);
    expect(dryJson.dataPreserved).toBe(true);
    expect(dryJson.planned.length).toBeGreaterThan(0);
    expect(existsSync(fx.cliInLocalBin)).toBe(true);

    // 3. --yes --json uninstalls CLI + Desktop while preserving ~/.huma/
    const execKeep = await runCli(["uninstall", "--yes", "--json"]);
    expect(execKeep.exitCode).toBe(0);
    const keepJson = JSON.parse(execKeep.stdout) as { dataPreserved: boolean; removed: unknown[] };
    expect(keepJson.dataPreserved).toBe(true);
    expect(keepJson.removed.length).toBeGreaterThan(0);
    expect(existsSync(fx.cliInLocalBin)).toBe(false);
    expect(existsSync(fx.dataMarker)).toBe(true);

    // 4. --purge --yes --json deletes ~/.huma/ and does NOT recreate update cache after uninstall
    const execPurge = await runCli(["uninstall", "--purge", "--yes", "--json"]);
    expect(execPurge.exitCode).toBe(0);
    const purgeJson = JSON.parse(execPurge.stdout) as { purge: boolean; dataPreserved: boolean };
    expect(purgeJson.purge).toBe(true);
    expect(purgeJson.dataPreserved).toBe(false);
    expect(existsSync(fx.humaHome)).toBe(false);
  });

  test("scripts/uninstall.sh passes POSIX sh -n, refuses dangerous HUMA_HOME, preserves data by default, and supports --dry-run & --purge", async () => {
    const syntax = Bun.spawnSync(["sh", "-n", UNINSTALL_SH], { stdout: "pipe", stderr: "pipe" });
    expect(syntax.exitCode).toBe(0);

    // Zero emojis in scripts/uninstall.sh
    const scriptText = readFileSync(UNINSTALL_SH, "utf-8");
    expect(/[\u{1F300}-\u{1FAFF}\u{2600}-\u{27BF}]/u.test(scriptText)).toBe(false);

    const fx = seedFakeMacInstall();
    const runSh = async (args: string[], extraEnv?: Record<string, string>) => {
      const proc = Bun.spawn(["sh", UNINSTALL_SH, ...args], {
        cwd: fx.homeDir,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
        env: {
          ...process.env,
          HOME: fx.homeDir,
          HUMA_HOME: fx.humaHome,
          HUMA_SKIP_SYSTEM_CALLS: "1",
          ...(extraEnv ?? {}),
        },
      });
      const [stdout, stderr, exitCode] = await Promise.all([
        new Response(proc.stdout).text(),
        new Response(proc.stderr).text(),
        proc.exited,
      ]);
      return { exitCode, stdout, stderr };
    };

    // Refuses non-TTY without --yes
    expect((await runSh([])).exitCode).not.toBe(0);

    // Refuses purging $HOME or /
    expect((await runSh(["--purge", "--yes"], { HUMA_HOME: "/" })).exitCode).not.toBe(0);
    expect((await runSh(["--purge", "--yes"], { HUMA_HOME: fx.homeDir })).exitCode).not.toBe(0);

    // --dry-run leaves everything intact
    const dry = await runSh(["--dry-run"]);
    expect(dry.exitCode).toBe(0);
    expect(dry.stdout).toContain("[dry-run]");
    expect(existsSync(fx.cliInLocalBin)).toBe(true);

    // --yes removes CLI + Desktop, preserves ~/.huma/ and non-huma bin
    const keep = await runSh(["--yes"]);
    expect(keep.exitCode).toBe(0);
    expect(existsSync(fx.cliInLocalBin)).toBe(false);
    expect(existsSync(fx.otherBin)).toBe(true);
    expect(existsSync(fx.dataMarker)).toBe(true);

    // --purge --yes removes ~/.huma/
    const purged = await runSh(["--purge", "--yes"]);
    expect(purged.exitCode).toBe(0);
    expect(existsSync(fx.humaHome)).toBe(false);
    expect(existsSync(fx.otherBin)).toBe(true);
  });
});
