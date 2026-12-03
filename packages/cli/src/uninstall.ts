import { existsSync, lstatSync, rmSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import {
  createHumaPaths,
  getDaemonStatus,
  isMacOsTccProtectedPath,
  resolveHumaHome,
  stopDaemonProcess,
} from "@huma/core";
import { uninstallLaunchAgentAutostart } from "./autostart.ts";

export type UninstallMode = "all" | "cli-only" | "desktop-only";
export type UninstallItemKind = "daemon" | "autostart" | "cli" | "app" | "cache" | "data";

export interface UninstallPlanItem {
  readonly kind: UninstallItemKind;
  readonly label: string;
  readonly path: string;
  readonly exists: boolean;
  readonly target: "cli" | "desktop" | "shared" | "data";
  readonly isDirectory?: boolean;
}

export interface UninstallPlan {
  readonly mode: UninstallMode;
  readonly removeCli: boolean;
  readonly removeDesktop: boolean;
  readonly purge: boolean;
  readonly dryRun: boolean;
  readonly platform: NodeJS.Platform;
  readonly homeDir: string;
  readonly humaHome: string;
  readonly items: readonly UninstallPlanItem[];
}

export interface BuildUninstallPlanOptions {
  readonly cliOnly?: boolean;
  readonly desktopOnly?: boolean;
  readonly purge?: boolean;
  readonly dryRun?: boolean;
  readonly humaHome?: string;
  readonly homeDir?: string;
  readonly platform?: NodeJS.Platform;
  readonly env?: Record<string, string | undefined>;
  /** Override `/Applications` dir on macOS (or `null` to omit system apps dir in isolated tests). */
  readonly systemApplicationsDir?: string | null;
  /** Override `/usr/local/bin` dir on Unix (or `null` to omit system bin dir in isolated tests). */
  readonly usrLocalBinDir?: string | null;
}

export interface ExecuteUninstallOptions extends BuildUninstallPlanOptions {
  /** Skip host OS process/service calls (`osascript`, `pkill`, `launchctl`, `lsregister`, `systemctl`). */
  readonly skipSystemCalls?: boolean;
}

export interface UninstallItemError {
  readonly kind: UninstallItemKind;
  readonly path: string;
  readonly reason: string;
}

export interface UninstallResult {
  readonly mode: UninstallMode;
  readonly dryRun: boolean;
  readonly purge: boolean;
  readonly dataPreserved: boolean;
  readonly humaHome: string;
  readonly daemonStopped: boolean;
  readonly desktopQuit: boolean;
  readonly planned: readonly UninstallPlanItem[];
  readonly removed: readonly UninstallPlanItem[];
  readonly skipped: readonly UninstallPlanItem[];
  readonly errors: readonly UninstallItemError[];
}

const ALLOWED_CLI_FILENAMES = new Set(["huma", "huma.exe"]);

const FORBIDDEN_SYSTEM_PATHS_LOWER = new Set([
  "/",
  "/applications",
  "/bin",
  "/dev",
  "/etc",
  "/home",
  "/library",
  "/opt",
  "/private",
  "/proc",
  "/root",
  "/sbin",
  "/sys",
  "/system",
  "/tmp",
  "/users",
  "/usr",
  "/usr/bin",
  "/usr/local",
  "/usr/local/bin",
  "/var",
]);

function normalizePathForCompare(rawPath: string, platform: NodeJS.Platform): string {
  const normalized = resolve(rawPath).replace(/\\/g, "/");
  const trimmed = normalized.length > 1 ? normalized.replace(/\/+$/, "") : normalized;
  return platform === "win32" || platform === "darwin" ? trimmed.toLowerCase() : trimmed;
}

function isFilesystemRootPath(absPath: string): boolean {
  const norm = absPath.replace(/\\/g, "/");
  if (norm === "/" || /^[A-Za-z]:\/?$/.test(norm)) {
    return true;
  }
  return dirname(absPath) === absPath;
}

function pathExistsOrSymlink(targetPath: string): boolean {
  try {
    lstatSync(targetPath);
    return true;
  } catch {
    return existsSync(targetPath);
  }
}

/**
 * Strictly validates that `targetPath` is safe to remove for the given `kind`.
 * Refuses filesystem roots, `$HOME`, ancestors of `$HOME`, system roots, macOS TCC folders,
 * non-`huma` binaries for `cli`, and non-`.app` paths for macOS `app`.
 */
export function assertSafeRemovalPath(
  targetPath: string,
  kind: UninstallItemKind,
  options: { homeDir: string; platform?: NodeJS.Platform },
): string {
  const platform = options.platform ?? process.platform;
  const trimmed = targetPath.trim();
  if (!trimmed) {
    throw new Error(`Refusing to remove empty path for "${kind}".`);
  }

  const absTarget = resolve(trimmed);
  const absHome = resolve(options.homeDir);

  if (isFilesystemRootPath(absTarget)) {
    throw new Error(`Refusing to remove filesystem root "${absTarget}".`);
  }

  const cmpTarget = normalizePathForCompare(absTarget, platform);
  const cmpHome = normalizePathForCompare(absHome, platform);

  if (cmpTarget === cmpHome) {
    throw new Error(`Refusing to remove home directory "${absTarget}".`);
  }

  // Refuse any ancestor of $HOME (e.g. /Users or C:\Users)
  if (cmpHome.startsWith(`${cmpTarget}/`)) {
    throw new Error(`Refusing to remove ancestor of home directory "${absTarget}".`);
  }

  // Refuse well-known system root directories
  const lowerPosix = absTarget.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
  if (
    FORBIDDEN_SYSTEM_PATHS_LOWER.has(lowerPosix) ||
    /^[a-z]:\/(?:windows|users|program files(?: \(x86\))?|programdata)$/i.test(lowerPosix)
  ) {
    throw new Error(`Refusing to remove protected system directory "${absTarget}".`);
  }

  // Never delete inside macOS TCC-protected user folders
  if (isMacOsTccProtectedPath(absTarget, absHome, platform)) {
    throw new Error(`Refusing to touch macOS TCC-protected path "${absTarget}".`);
  }

  if (kind === "cli") {
    const fileName = basename(absTarget).toLowerCase();
    if (!ALLOWED_CLI_FILENAMES.has(fileName)) {
      throw new Error(
        `Refusing to remove non-huma CLI binary "${absTarget}" (expected filename "huma" or "huma.exe").`,
      );
    }
  }

  if (kind === "app" && platform === "darwin") {
    const appName = basename(absTarget);
    if (!appName.endsWith(".app") || appName === ".app") {
      throw new Error(`Refusing to remove non-.app bundle path "${absTarget}".`);
    }
  }

  return absTarget;
}

function runBestEffort(cmd: string[], timeoutMs = 5000): boolean {
  try {
    const proc = Bun.spawnSync(cmd, {
      stdin: "ignore",
      stdout: "ignore",
      stderr: "ignore",
      timeout: timeoutMs,
    });
    return proc.exitCode === 0;
  } catch {
    return false;
  }
}

function resolveMode(cliOnly?: boolean, desktopOnly?: boolean): UninstallMode {
  if (cliOnly && desktopOnly) {
    throw new Error('Conflicting options: "--cli-only" and "--desktop-only" cannot be combined.');
  }
  if (cliOnly) return "cli-only";
  if (desktopOnly) return "desktop-only";
  return "all";
}

export function buildUninstallPlan(options: BuildUninstallPlanOptions = {}): UninstallPlan {
  const mode = resolveMode(options.cliOnly, options.desktopOnly);
  const removeCli = mode !== "desktop-only";
  const removeDesktop = mode !== "cli-only";
  const purge = Boolean(options.purge);
  const dryRun = Boolean(options.dryRun);
  const platform = options.platform ?? process.platform;
  const hostHome = resolve(homedir());
  const homeDir = options.homeDir ? resolve(options.homeDir) : hostHome;
  const isIsolatedHome = Boolean(options.homeDir && homeDir !== hostHome);
  const env = options.env ?? (isIsolatedHome ? {} : process.env);
  const skipHostSystemDirs = isIsolatedHome || env.HUMA_UNINSTALL_SKIP_SYSTEM_CALLS === "1";

  const humaHome = options.humaHome
    ? resolve(options.humaHome)
    : isIsolatedHome
      ? join(homeDir, ".huma")
      : resolveHumaHome();

  // Validate purge target immediately so invalid/dangerous HUMA_HOME fails before anything runs
  if (purge) {
    assertSafeRemovalPath(humaHome, "data", { homeDir, platform });
  }

  const paths = createHumaPaths(humaHome);
  const items: UninstallPlanItem[] = [];
  const seenPaths = new Set<string>();

  const pushItem = (item: Omit<UninstallPlanItem, "exists"> & { exists?: boolean }) => {
    const normKey = `${item.kind}:${normalizePathForCompare(item.path, platform)}`;
    if (seenPaths.has(normKey)) {
      return;
    }
    seenPaths.add(normKey);
    items.push({
      ...item,
      path: resolve(item.path),
      exists: item.exists ?? pathExistsOrSymlink(item.path),
    });
  };

  // 1. Background daemon status
  const daemonStatus = getDaemonStatus(paths);
  pushItem({
    kind: "daemon",
    label: "Huma background daemon",
    path: paths.daemonPidPath,
    exists: daemonStatus.running || pathExistsOrSymlink(paths.daemonPidPath),
    target: "shared",
    isDirectory: false,
  });

  // 2. Autostart entries
  if (platform === "darwin") {
    const launchAgentsDir = join(homeDir, "Library", "LaunchAgents");
    if (removeCli) {
      pushItem({
        kind: "autostart",
        label: "macOS daemon LaunchAgent (dev.huma.daemon)",
        path: join(launchAgentsDir, "dev.huma.daemon.plist"),
        target: "cli",
        isDirectory: false,
      });
    }
    if (removeDesktop) {
      for (const plist of [
        "dev.huma.menubar.plist",
        "Huma.plist",
        "dev.huma.app.plist",
        "io.huma.app.plist",
      ]) {
        pushItem({
          kind: "autostart",
          label: `macOS desktop LaunchAgent (${plist})`,
          path: join(launchAgentsDir, plist),
          target: "desktop",
          isDirectory: false,
        });
      }
    }
  } else if (platform === "linux") {
    const xdgConfig = env.XDG_CONFIG_HOME?.trim()
      ? resolve(env.XDG_CONFIG_HOME.trim())
      : join(homeDir, ".config");
    if (removeCli) {
      pushItem({
        kind: "autostart",
        label: "Linux systemd user service (huma-daemon.service)",
        path: join(xdgConfig, "systemd", "user", "huma-daemon.service"),
        target: "cli",
        isDirectory: false,
      });
    }
    if (removeDesktop) {
      for (const entry of ["huma.desktop", "Huma.desktop", "dev.huma.menubar.desktop"]) {
        pushItem({
          kind: "autostart",
          label: `Linux desktop autostart (${entry})`,
          path: join(xdgConfig, "autostart", entry),
          target: "desktop",
          isDirectory: false,
        });
      }
    }
  } else if (platform === "win32") {
    const appData = env.APPDATA?.trim() || join(homeDir, "AppData", "Roaming");
    if (removeDesktop) {
      pushItem({
        kind: "autostart",
        label: "Windows Startup shortcut (Huma.lnk)",
        path: join(appData, "Microsoft", "Windows", "Start Menu", "Programs", "Startup", "Huma.lnk"),
        target: "desktop",
        isDirectory: false,
      });
    }
  }

  // 3. Allowlisted CLI binaries (strictly filename `huma` or `huma.exe`)
  if (removeCli) {
    const cliFileName = platform === "win32" ? "huma.exe" : "huma";
    const cliCandidates: Array<{ label: string; path: string }> = [
      { label: "Huma CLI binary (~/.huma/bin)", path: join(humaHome, "bin", cliFileName) },
      { label: "Huma CLI binary (~/.local/bin)", path: join(homeDir, ".local", "bin", cliFileName) },
    ];

    const customBinDir = env.HUMA_BIN_DIR?.trim() || env.HUMA_INSTALL_DIR?.trim();
    if (customBinDir) {
      cliCandidates.push({
        label: `Huma CLI binary (${customBinDir})`,
        path: join(resolve(customBinDir), cliFileName),
      });
    }

    if (platform === "win32") {
      const localAppData = env.LOCALAPPDATA?.trim() || join(homeDir, "AppData", "Local");
      cliCandidates.push({
        label: "Huma CLI binary (%LOCALAPPDATA%\\Huma\\bin)",
        path: join(localAppData, "Huma", "bin", cliFileName),
      });
    } else {
      const usrLocalBin =
        options.usrLocalBinDir !== undefined
          ? options.usrLocalBinDir
          : skipHostSystemDirs
            ? null
            : "/usr/local/bin";
      if (usrLocalBin) {
        cliCandidates.push({
          label: `Huma CLI binary (${usrLocalBin})`,
          path: join(usrLocalBin, cliFileName),
        });
      }
    }

    for (const candidate of cliCandidates) {
      try {
        const safe = assertSafeRemovalPath(candidate.path, "cli", { homeDir, platform });
        pushItem({
          kind: "cli",
          label: candidate.label,
          path: safe,
          target: "cli",
          isDirectory: false,
        });
      } catch {
        // Ignore unsafe custom env paths
      }
    }
  }

  // 4. Desktop application bundles & caches
  if (removeDesktop) {
    if (platform === "darwin") {
      const sysAppsDir =
        options.systemApplicationsDir !== undefined
          ? options.systemApplicationsDir
          : skipHostSystemDirs
            ? null
            : "/Applications";
      if (sysAppsDir) {
        pushItem({
          kind: "app",
          label: "Huma Desktop app (/Applications/Huma.app)",
          path: join(sysAppsDir, "Huma.app"),
          target: "desktop",
          isDirectory: true,
        });
      }
      const customAppDir = env.HUMA_APP_DIR?.trim();
      if (customAppDir) {
        pushItem({
          kind: "app",
          label: `Huma Desktop app (${customAppDir}/Huma.app)`,
          path: join(resolve(customAppDir), "Huma.app"),
          target: "desktop",
          isDirectory: true,
        });
      }
      pushItem({
        kind: "app",
        label: "Huma Desktop app (~/Applications/Huma.app)",
        path: join(homeDir, "Applications", "Huma.app"),
        target: "desktop",
        isDirectory: true,
      });

      const bundleIds = ["dev.huma.menubar", "io.huma.app"] as const;
      for (const bid of bundleIds) {
        const suffix = bid === "io.huma.app" ? " (legacy)" : "";
        pushItem({
          kind: "cache",
          label: `macOS Caches (${bid})${suffix}`,
          path: join(homeDir, "Library", "Caches", bid),
          target: "desktop",
          isDirectory: true,
        });
        pushItem({
          kind: "cache",
          label: `macOS WebKit data (${bid})${suffix}`,
          path: join(homeDir, "Library", "WebKit", bid),
          target: "desktop",
          isDirectory: true,
        });
        pushItem({
          kind: "cache",
          label: `macOS Application Support (${bid})${suffix}`,
          path: join(homeDir, "Library", "Application Support", bid),
          target: "desktop",
          isDirectory: true,
        });
        pushItem({
          kind: "cache",
          label: `macOS Saved Application State (${bid})${suffix}`,
          path: join(homeDir, "Library", "Saved Application State", `${bid}.savedState`),
          target: "desktop",
          isDirectory: true,
        });
        pushItem({
          kind: "cache",
          label: `macOS Preferences (${bid}.plist)${suffix}`,
          path: join(homeDir, "Library", "Preferences", `${bid}.plist`),
          target: "desktop",
          isDirectory: false,
        });
      }
    } else if (platform === "win32") {
      const localAppData = env.LOCALAPPDATA?.trim() || join(homeDir, "AppData", "Local");
      const appData = env.APPDATA?.trim() || join(homeDir, "AppData", "Roaming");
      pushItem({
        kind: "app",
        label: "Huma Desktop app (%LOCALAPPDATA%\\Huma)",
        path: join(localAppData, "Huma"),
        target: "desktop",
        isDirectory: true,
      });
      pushItem({
        kind: "cache",
        label: "Huma Desktop data (%APPDATA%\\dev.huma.menubar)",
        path: join(appData, "dev.huma.menubar"),
        target: "desktop",
        isDirectory: true,
      });
      pushItem({
        kind: "cache",
        label: "Huma Desktop cache (%LOCALAPPDATA%\\dev.huma.menubar)",
        path: join(localAppData, "dev.huma.menubar"),
        target: "desktop",
        isDirectory: true,
      });
      pushItem({
        kind: "cache",
        label: "Huma Desktop data (%APPDATA%\\io.huma.app, legacy)",
        path: join(appData, "io.huma.app"),
        target: "desktop",
        isDirectory: true,
      });
    } else {
      const xdgConfig = env.XDG_CONFIG_HOME?.trim()
        ? resolve(env.XDG_CONFIG_HOME.trim())
        : join(homeDir, ".config");
      const xdgCache = env.XDG_CACHE_HOME?.trim()
        ? resolve(env.XDG_CACHE_HOME.trim())
        : join(homeDir, ".cache");
      const xdgData = env.XDG_DATA_HOME?.trim()
        ? resolve(env.XDG_DATA_HOME.trim())
        : join(homeDir, ".local", "share");

      for (const appImg of ["Huma.AppImage", "Huma-linux-x64.AppImage"]) {
        pushItem({
          kind: "app",
          label: `Huma Desktop AppImage (${appImg})`,
          path: join(homeDir, ".local", "bin", appImg),
          target: "desktop",
          isDirectory: false,
        });
      }
      for (const desktopEntry of ["huma.desktop", "Huma.desktop"]) {
        pushItem({
          kind: "app",
          label: `Linux desktop entry (${desktopEntry})`,
          path: join(xdgData, "applications", desktopEntry),
          target: "desktop",
          isDirectory: false,
        });
      }
      for (const bid of ["dev.huma.menubar", "io.huma.app"] as const) {
        const suffix = bid === "io.huma.app" ? " (legacy)" : "";
        pushItem({
          kind: "cache",
          label: `Linux config (${bid})${suffix}`,
          path: join(xdgConfig, bid),
          target: "desktop",
          isDirectory: true,
        });
        pushItem({
          kind: "cache",
          label: `Linux cache (${bid})${suffix}`,
          path: join(xdgCache, bid),
          target: "desktop",
          isDirectory: true,
        });
        pushItem({
          kind: "cache",
          label: `Linux data (${bid})${suffix}`,
          path: join(xdgData, bid),
          target: "desktop",
          isDirectory: true,
        });
      }
    }
  }

  // 5. Local repository & credentials (~/.huma/) — ONLY when --purge is explicitly passed!
  if (purge) {
    pushItem({
      kind: "data",
      label: "Huma local session repository & credentials",
      path: humaHome,
      target: "data",
      isDirectory: true,
    });
  }

  return {
    mode,
    removeCli,
    removeDesktop,
    purge,
    dryRun,
    platform,
    homeDir,
    humaHome,
    items,
  };
}

async function quitRunningDesktopApp(platform: NodeJS.Platform): Promise<boolean> {
  if (platform === "darwin") {
    const quitAppleScript = runBestEffort(
      ["osascript", "-e", 'tell application "Huma" to quit'],
      3000,
    );
    if (quitAppleScript) {
      await Bun.sleep(400);
    }
    const killed = runBestEffort(["pkill", "-x", "Huma"], 2000) ||
      runBestEffort(["pkill", "-x", "huma-desktop"], 2000);
    return quitAppleScript || killed;
  }
  if (platform === "linux") {
    return runBestEffort(["pkill", "-x", "huma-desktop"], 2000);
  }
  if (platform === "win32") {
    return runBestEffort(["taskkill", "/IM", "Huma.exe", "/T"], 3000);
  }
  return false;
}

const MACOS_LSREGISTER_PATH =
  "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

export async function executeUninstall(
  options: ExecuteUninstallOptions = {},
): Promise<UninstallResult> {
  const plan = buildUninstallPlan(options);
  const hostHome = resolve(homedir());
  const isIsolatedHome = Boolean(options.homeDir && resolve(options.homeDir) !== hostHome);
  const env = options.env ?? (isIsolatedHome ? {} : process.env);
  const skipSystemCalls =
    options.skipSystemCalls ?? (isIsolatedHome || env.HUMA_UNINSTALL_SKIP_SYSTEM_CALLS === "1");

  if (plan.dryRun) {
    return {
      mode: plan.mode,
      dryRun: true,
      purge: plan.purge,
      dataPreserved: !plan.purge,
      humaHome: plan.humaHome,
      daemonStopped: false,
      desktopQuit: false,
      planned: plan.items,
      removed: [],
      skipped: plan.items,
      errors: [],
    };
  }

  const removed: UninstallPlanItem[] = [];
  const skipped: UninstallPlanItem[] = [];
  const errors: UninstallItemError[] = [];

  // Step 1: Stop huma daemon cleanly
  let daemonStopped = false;
  const paths = createHumaPaths(plan.humaHome);
  const daemonItem = plan.items.find((i) => i.kind === "daemon");
  try {
    const stopRes = await stopDaemonProcess(paths);
    daemonStopped = stopRes.wasRunning;
    if (daemonItem) {
      if (daemonStopped || daemonItem.exists) {
        removed.push(daemonItem);
      } else {
        skipped.push(daemonItem);
      }
    }
  } catch (err) {
    if (daemonItem) {
      errors.push({
        kind: "daemon",
        path: daemonItem.path,
        reason: err instanceof Error ? err.message : String(err),
      });
    }
  }

  // Step 2: Quit running Huma Desktop app gracefully when removing Desktop
  let desktopQuit = false;
  if (plan.removeDesktop && !skipSystemCalls) {
    desktopQuit = await quitRunningDesktopApp(plan.platform);
  }

  // Step 3: Remove autostart entries (CLI LaunchAgent via autostart helper + Desktop autostart)
  const launchAgentsDir = join(plan.homeDir, "Library", "LaunchAgents");
  if (plan.platform === "darwin" && plan.removeCli) {
    try {
      uninstallLaunchAgentAutostart({
        launchAgentsDir,
        platform: "darwin",
        dryRun: false,
        skipLaunchctl: skipSystemCalls,
      });
    } catch {
      // Fall through to per-item removal below
    }
  }

  const uid = typeof process.getuid === "function" ? process.getuid() : null;

  for (const item of plan.items) {
    if (item.kind === "daemon") {
      continue;
    }

    if (!item.exists && !pathExistsOrSymlink(item.path)) {
      skipped.push(item);
      continue;
    }

    try {
      const safePath = assertSafeRemovalPath(item.path, item.kind, {
        homeDir: plan.homeDir,
        platform: plan.platform,
      });

      if (item.kind === "autostart" && !skipSystemCalls) {
        if (plan.platform === "darwin" && uid !== null) {
          runBestEffort(["launchctl", "bootout", `gui/${uid}`, safePath], 3000);
        } else if (plan.platform === "linux" && safePath.endsWith(".service")) {
          runBestEffort(["systemctl", "--user", "disable", "--now", basename(safePath)], 3000);
        }
      }

      if (item.kind === "app" && plan.platform === "darwin" && !skipSystemCalls) {
        if (existsSync(MACOS_LSREGISTER_PATH)) {
          runBestEffort([MACOS_LSREGISTER_PATH, "-u", safePath], 4000);
        }
      }

      if (item.kind === "cli") {
        // Strictly check that CLI target is a file or symlink (never recursively delete a directory)
        let st;
        try {
          st = lstatSync(safePath);
        } catch {
          st = null;
        }
        if (st?.isDirectory()) {
          throw new Error(`Refusing to recursively remove directory at CLI path "${safePath}".`);
        }
        rmSync(safePath, { force: true });
      } else {
        rmSync(safePath, { recursive: Boolean(item.isDirectory), force: true });
      }

      removed.push(item);
    } catch (err) {
      errors.push({
        kind: item.kind,
        path: item.path,
        reason: err instanceof Error ? err.message : String(err),
      });
    }
  }

  // Best-effort Windows Registry Run cleanup when removing Desktop on Windows
  if (plan.platform === "win32" && plan.removeDesktop && !skipSystemCalls) {
    runBestEffort(
      [
        "reg",
        "delete",
        "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run",
        "/v",
        "Huma",
        "/f",
      ],
      3000,
    );
  }

  return {
    mode: plan.mode,
    dryRun: false,
    purge: plan.purge,
    dataPreserved: !plan.purge || errors.some((e) => e.kind === "data"),
    humaHome: plan.humaHome,
    daemonStopped,
    desktopQuit,
    planned: plan.items,
    removed,
    skipped,
    errors,
  };
}
