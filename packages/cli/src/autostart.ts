import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import {
  createHumaPaths,
  DEFAULT_DAEMON_IDLE_SECONDS,
  type HumaPaths,
} from "@huma/core";
import { type HumaInvocation, resolveHumaInvocation } from "./daemon.ts";

export const DAEMON_LAUNCH_AGENT_LABEL = "dev.huma.daemon";
export const MENUBAR_LAUNCH_AGENT_LABEL = "dev.huma.menubar";

export interface LaunchAgentPlistSpec {
  readonly label: string;
  readonly programArguments: readonly string[];
  readonly standardOutPath: string;
  readonly standardErrorPath: string;
  readonly environmentVariables: Readonly<Record<string, string>>;
  readonly runAtLoad: boolean;
  readonly keepAliveOnCrashOnly: boolean;
  readonly throttleIntervalSeconds: number;
  readonly processType?: "Background" | "Interactive";
  readonly limitLoadToSessionType?: "Aqua";
}

export interface AutostartCommonOptions {
  readonly humaHome?: string;
  readonly harnessHome?: string;
  readonly launchAgentsDir?: string;
  readonly platform?: NodeJS.Platform;
  readonly dryRun?: boolean;
  readonly skipLaunchctl?: boolean;
}

export interface AutostartInstallOptions extends AutostartCommonOptions {
  readonly menubar?: boolean;
  readonly intervalMs?: number;
  readonly idleSeconds?: number;
  readonly remoteName?: string | null;
  readonly autoPush?: boolean;
  readonly invocation?: HumaInvocation;
}

export interface AutostartUninstallOptions extends AutostartCommonOptions {}

export interface AutostartStatusOptions extends AutostartCommonOptions {}

export interface LaunchAgentItemResult {
  readonly label: string;
  readonly plistPath: string;
  readonly installed: boolean;
  readonly loaded: boolean | null;
  readonly plistXml?: string;
  readonly launchctlMessage?: string;
}

export interface AutostartInstallResult {
  readonly platform: NodeJS.Platform;
  readonly dryRun: boolean;
  readonly launchAgentsDir: string;
  readonly launchctlInvoked: boolean;
  readonly daemon: LaunchAgentItemResult;
  readonly menubar: LaunchAgentItemResult | null;
}

export interface AutostartUninstallResult {
  readonly platform: NodeJS.Platform;
  readonly dryRun: boolean;
  readonly launchAgentsDir: string;
  readonly launchctlInvoked: boolean;
  readonly daemon: {
    readonly label: string;
    readonly plistPath: string;
    readonly existed: boolean;
    readonly removed: boolean;
  };
  readonly menubar: {
    readonly label: string;
    readonly plistPath: string;
    readonly existed: boolean;
    readonly removed: boolean;
  };
}

export interface AutostartStatusResult {
  readonly platform: NodeJS.Platform;
  readonly supported: boolean;
  readonly launchAgentsDir: string;
  readonly daemon: {
    readonly label: string;
    readonly plistPath: string;
    readonly installed: boolean;
    readonly loaded: boolean | null;
    readonly idleSeconds: number | null;
  };
  readonly menubar: {
    readonly label: string;
    readonly plistPath: string;
    readonly installed: boolean;
    readonly loaded: boolean | null;
  };
}

export function getDefaultLaunchAgentsDir(): string {
  return join(homedir(), "Library", "LaunchAgents");
}

export function getLaunchAgentPlistPath(label: string, launchAgentsDir?: string): string {
  const dir = launchAgentsDir ? resolve(launchAgentsDir) : getDefaultLaunchAgentsDir();
  return join(dir, `${label}.plist`);
}

export function xmlEscape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&apos;");
}

export function generateLaunchAgentPlistXml(spec: LaunchAgentPlistSpec): string {
  const lines: string[] = [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">',
    '<plist version="1.0">',
    "<dict>",
    "  <key>Label</key>",
    `  <string>${xmlEscape(spec.label)}</string>`,
    "  <key>ProgramArguments</key>",
    "  <array>",
  ];

  for (const arg of spec.programArguments) {
    lines.push(`    <string>${xmlEscape(arg)}</string>`);
  }
  lines.push("  </array>");

  lines.push("  <key>RunAtLoad</key>");
  lines.push(spec.runAtLoad ? "  <true/>" : "  <false/>");

  if (spec.keepAliveOnCrashOnly) {
    lines.push("  <key>KeepAlive</key>");
    lines.push("  <dict>");
    lines.push("    <key>SuccessfulExit</key>");
    lines.push("    <false/>");
    lines.push("  </dict>");
  }

  lines.push("  <key>ThrottleInterval</key>");
  lines.push(`  <integer>${Math.max(1, Math.round(spec.throttleIntervalSeconds))}</integer>`);

  if (spec.processType) {
    lines.push("  <key>ProcessType</key>");
    lines.push(`  <string>${xmlEscape(spec.processType)}</string>`);
  }

  if (spec.limitLoadToSessionType) {
    lines.push("  <key>LimitLoadToSessionType</key>");
    lines.push(`  <string>${xmlEscape(spec.limitLoadToSessionType)}</string>`);
  }

  const envKeys = Object.keys(spec.environmentVariables).sort();
  if (envKeys.length > 0) {
    lines.push("  <key>EnvironmentVariables</key>");
    lines.push("  <dict>");
    for (const key of envKeys) {
      const val = spec.environmentVariables[key];
      if (val !== undefined) {
        lines.push(`    <key>${xmlEscape(key)}</key>`);
        lines.push(`    <string>${xmlEscape(val)}</string>`);
      }
    }
    lines.push("  </dict>");
  }

  lines.push("  <key>StandardOutPath</key>");
  lines.push(`  <string>${xmlEscape(spec.standardOutPath)}</string>`);
  lines.push("  <key>StandardErrorPath</key>");
  lines.push(`  <string>${xmlEscape(spec.standardErrorPath)}</string>`);
  lines.push("</dict>");
  lines.push("</plist>");

  return `${lines.join("\n")}\n`;
}

function buildLaunchAgentPathEnv(executablePath: string): string {
  const home = homedir();
  const candidates = [
    dirname(executablePath),
    join(home, ".bun", "bin"),
    join(home, ".local", "bin"),
    "/opt/homebrew/bin",
    "/opt/homebrew/sbin",
    "/usr/local/bin",
    "/usr/bin",
    "/bin",
    "/usr/sbin",
    "/sbin",
  ];

  const seen = new Set<string>();
  const deduped: string[] = [];
  for (const entry of candidates) {
    if (entry && !seen.has(entry)) {
      seen.add(entry);
      deduped.push(entry);
    }
  }
  return deduped.join(":");
}

function buildCommonCliArgsAndEnv(
  paths: HumaPaths,
  invocation: HumaInvocation,
  harnessHome?: string,
): {
  readonly prefixArgs: string[];
  readonly env: Record<string, string>;
} {
  const defaultHome = join(homedir(), ".huma");
  const isCustomHome = resolve(paths.home) !== resolve(defaultHome);
  const prefixArgs: string[] = [...invocation.argv];
  const env: Record<string, string> = {
    PATH: buildLaunchAgentPathEnv(invocation.executablePath),
  };

  if (isCustomHome) {
    prefixArgs.push("--home", paths.home);
    env.HUMA_HOME = paths.home;
  }

  if (harnessHome && harnessHome.trim().length > 0) {
    const resolvedHarness = resolve(harnessHome);
    prefixArgs.push("--harness-home", resolvedHarness);
    env.HUMA_HARNESS_HOME = resolvedHarness;
  }

  return { prefixArgs, env };
}

export function buildDaemonLaunchAgentSpec(options: {
  readonly paths: HumaPaths;
  readonly invocation: HumaInvocation;
  readonly harnessHome?: string;
  readonly intervalMs?: number;
  readonly idleSeconds?: number;
  readonly remoteName?: string | null;
  readonly autoPush?: boolean;
}): LaunchAgentPlistSpec {
  const intervalMs = Math.max(500, Math.round(options.intervalMs ?? 30_000));
  const idleSeconds = Math.max(0, options.idleSeconds ?? DEFAULT_DAEMON_IDLE_SECONDS);
  const { prefixArgs, env } = buildCommonCliArgsAndEnv(
    options.paths,
    options.invocation,
    options.harnessHome,
  );

  const programArguments = [
    ...prefixArgs,
    "daemon",
    "_run",
    "--interval-ms",
    String(intervalMs),
    "--idle-seconds",
    String(idleSeconds),
    ...(options.remoteName ? ["--remote", options.remoteName] : []),
    ...(options.autoPush === false ? ["--no-push"] : []),
  ];

  return {
    label: DAEMON_LAUNCH_AGENT_LABEL,
    programArguments,
    standardOutPath: options.paths.daemonLogPath,
    standardErrorPath: options.paths.daemonLogPath,
    environmentVariables: env,
    runAtLoad: true,
    keepAliveOnCrashOnly: true,
    throttleIntervalSeconds: 10,
    processType: "Background",
  };
}

export function buildMenubarLaunchAgentSpec(options: {
  readonly paths: HumaPaths;
  readonly invocation: HumaInvocation;
  readonly harnessHome?: string;
}): LaunchAgentPlistSpec {
  const { prefixArgs, env } = buildCommonCliArgsAndEnv(
    options.paths,
    options.invocation,
    options.harnessHome,
  );

  const programArguments = [...prefixArgs, "bar", "_run"];

  return {
    label: MENUBAR_LAUNCH_AGENT_LABEL,
    programArguments,
    standardOutPath: options.paths.menubarLogPath,
    standardErrorPath: options.paths.menubarLogPath,
    environmentVariables: env,
    runAtLoad: true,
    keepAliveOnCrashOnly: true,
    throttleIntervalSeconds: 10,
    processType: "Interactive",
    limitLoadToSessionType: "Aqua",
  };
}

function shouldInvokeLaunchctl(options: AutostartCommonOptions, platform: NodeJS.Platform): boolean {
  if (platform !== "darwin") return false;
  if (options.dryRun) return false;
  if (options.skipLaunchctl) return false;
  if (options.launchAgentsDir !== undefined) return false;
  return true;
}

function runLaunchctlSync(args: string[]): { exitCode: number; stdout: string; stderr: string } {
  try {
    const proc = Bun.spawnSync(["launchctl", ...args], {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    return {
      exitCode: proc.exitCode,
      stdout: proc.stdout.toString(),
      stderr: proc.stderr.toString(),
    };
  } catch (err: unknown) {
    return {
      exitCode: 1,
      stdout: "",
      stderr: err instanceof Error ? err.message : String(err),
    };
  }
}

function getMacOsGuiDomain(): string | null {
  const uid = typeof process.getuid === "function" ? process.getuid() : null;
  return uid !== null ? `gui/${uid}` : null;
}

function launchctlUnload(plistPath: string): void {
  const domain = getMacOsGuiDomain();
  if (domain) {
    const res = runLaunchctlSync(["bootout", domain, plistPath]);
    if (res.exitCode === 0) return;
  }
  runLaunchctlSync(["unload", "-w", plistPath]);
}

function launchctlLoad(plistPath: string): { loaded: boolean; message?: string } {
  // Always try bootout/unload first so updated plist reloads cleanly
  launchctlUnload(plistPath);

  const domain = getMacOsGuiDomain();
  if (domain) {
    const bootRes = runLaunchctlSync(["bootstrap", domain, plistPath]);
    if (bootRes.exitCode === 0) {
      return { loaded: true };
    }
    const loadRes = runLaunchctlSync(["load", "-w", plistPath]);
    if (loadRes.exitCode === 0) {
      return { loaded: true };
    }
    const msg = (bootRes.stderr || loadRes.stderr || "").trim();
    return { loaded: false, message: msg || undefined };
  }

  const loadRes = runLaunchctlSync(["load", "-w", plistPath]);
  return {
    loaded: loadRes.exitCode === 0,
    message: (loadRes.stderr || "").trim() || undefined,
  };
}

function launchctlIsLoaded(label: string): boolean | null {
  const domain = getMacOsGuiDomain();
  if (domain) {
    const printRes = runLaunchctlSync(["print", `${domain}/${label}`]);
    if (printRes.exitCode === 0) {
      return true;
    }
  }
  const listRes = runLaunchctlSync(["list", label]);
  return listRes.exitCode === 0;
}

function extractIdleSecondsFromPlist(plistPath: string): number | null {
  if (!existsSync(plistPath)) {
    return null;
  }
  try {
    const xml = readFileSync(plistPath, "utf-8");
    const match = /<string>--idle-seconds<\/string>\s*<string>(\d+(?:\.\d+)?)<\/string>/.exec(xml);
    if (!match?.[1]) {
      return null;
    }
    const parsed = Number.parseFloat(match[1]);
    return Number.isFinite(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

export function installLaunchAgentAutostart(
  options: AutostartInstallOptions = {},
): AutostartInstallResult {
  const platform = options.platform ?? process.platform;
  const allowSynthetic = Boolean(options.dryRun || options.launchAgentsDir !== undefined);
  if (platform !== "darwin" && !allowSynthetic) {
    throw new Error(
      `Login autostart via LaunchAgents is only supported on macOS (current platform: ${platform}). On Linux, consider running "huma daemon _run" under systemd --user.`,
    );
  }

  const paths = createHumaPaths(options.humaHome);
  const invocation = options.invocation ?? resolveHumaInvocation();
  const launchAgentsDir = options.launchAgentsDir
    ? resolve(options.launchAgentsDir)
    : getDefaultLaunchAgentsDir();
  const useLaunchctl = shouldInvokeLaunchctl(options, platform);

  const daemonSpec = buildDaemonLaunchAgentSpec({
    paths,
    invocation,
    harnessHome: options.harnessHome,
    intervalMs: options.intervalMs,
    idleSeconds: options.idleSeconds,
    remoteName: options.remoteName,
    autoPush: options.autoPush,
  });
  const daemonPlistPath = getLaunchAgentPlistPath(DAEMON_LAUNCH_AGENT_LABEL, launchAgentsDir);
  const daemonPlistXml = generateLaunchAgentPlistXml(daemonSpec);

  let daemonLoaded: boolean | null = null;
  let daemonMsg: string | undefined;

  if (!options.dryRun) {
    mkdirSync(launchAgentsDir, { recursive: true });
    writeFileSync(daemonPlistPath, daemonPlistXml, "utf-8");
    if (useLaunchctl) {
      const res = launchctlLoad(daemonPlistPath);
      daemonLoaded = res.loaded;
      daemonMsg = res.message;
    }
  }

  let menubarResult: LaunchAgentItemResult | null = null;
  if (options.menubar) {
    const menubarSpec = buildMenubarLaunchAgentSpec({
      paths,
      invocation,
      harnessHome: options.harnessHome,
    });
    const menubarPlistPath = getLaunchAgentPlistPath(MENUBAR_LAUNCH_AGENT_LABEL, launchAgentsDir);
    const menubarPlistXml = generateLaunchAgentPlistXml(menubarSpec);

    let menubarLoaded: boolean | null = null;
    let menubarMsg: string | undefined;

    if (!options.dryRun) {
      mkdirSync(launchAgentsDir, { recursive: true });
      writeFileSync(menubarPlistPath, menubarPlistXml, "utf-8");
      if (useLaunchctl) {
        const res = launchctlLoad(menubarPlistPath);
        menubarLoaded = res.loaded;
        menubarMsg = res.message;
      }
    }

    menubarResult = {
      label: MENUBAR_LAUNCH_AGENT_LABEL,
      plistPath: menubarPlistPath,
      installed: !options.dryRun,
      loaded: menubarLoaded,
      plistXml: menubarPlistXml,
      launchctlMessage: menubarMsg,
    };
  }

  return {
    platform,
    dryRun: Boolean(options.dryRun),
    launchAgentsDir,
    launchctlInvoked: useLaunchctl,
    daemon: {
      label: DAEMON_LAUNCH_AGENT_LABEL,
      plistPath: daemonPlistPath,
      installed: !options.dryRun,
      loaded: daemonLoaded,
      plistXml: daemonPlistXml,
      launchctlMessage: daemonMsg,
    },
    menubar: menubarResult,
  };
}

export function uninstallLaunchAgentAutostart(
  options: AutostartUninstallOptions = {},
): AutostartUninstallResult {
  const platform = options.platform ?? process.platform;
  const allowSynthetic = Boolean(options.dryRun || options.launchAgentsDir !== undefined);
  if (platform !== "darwin" && !allowSynthetic) {
    throw new Error(
      `Login autostart via LaunchAgents is only supported on macOS (current platform: ${platform}).`,
    );
  }

  const launchAgentsDir = options.launchAgentsDir
    ? resolve(options.launchAgentsDir)
    : getDefaultLaunchAgentsDir();
  const useLaunchctl = shouldInvokeLaunchctl(options, platform);

  const removeOne = (label: string) => {
    const plistPath = getLaunchAgentPlistPath(label, launchAgentsDir);
    const existed = existsSync(plistPath);
    if (!options.dryRun && existed) {
      if (useLaunchctl) {
        launchctlUnload(plistPath);
      }
      rmSync(plistPath, { force: true });
    }
    return {
      label,
      plistPath,
      existed,
      removed: !options.dryRun && existed,
    };
  };

  return {
    platform,
    dryRun: Boolean(options.dryRun),
    launchAgentsDir,
    launchctlInvoked: useLaunchctl,
    daemon: removeOne(DAEMON_LAUNCH_AGENT_LABEL),
    menubar: removeOne(MENUBAR_LAUNCH_AGENT_LABEL),
  };
}

export function getLaunchAgentAutostartStatus(
  options: AutostartStatusOptions = {},
): AutostartStatusResult {
  const platform = options.platform ?? process.platform;
  const supported = platform === "darwin";
  const launchAgentsDir = options.launchAgentsDir
    ? resolve(options.launchAgentsDir)
    : getDefaultLaunchAgentsDir();
  const useLaunchctl = shouldInvokeLaunchctl(options, platform);

  const daemonPlistPath = getLaunchAgentPlistPath(DAEMON_LAUNCH_AGENT_LABEL, launchAgentsDir);
  const menubarPlistPath = getLaunchAgentPlistPath(MENUBAR_LAUNCH_AGENT_LABEL, launchAgentsDir);

  const daemonInstalled = existsSync(daemonPlistPath);
  const menubarInstalled = existsSync(menubarPlistPath);

  return {
    platform,
    supported,
    launchAgentsDir,
    daemon: {
      label: DAEMON_LAUNCH_AGENT_LABEL,
      plistPath: daemonPlistPath,
      installed: daemonInstalled,
      loaded: useLaunchctl && daemonInstalled ? launchctlIsLoaded(DAEMON_LAUNCH_AGENT_LABEL) : null,
      idleSeconds: daemonInstalled ? extractIdleSecondsFromPlist(daemonPlistPath) : null,
    },
    menubar: {
      label: MENUBAR_LAUNCH_AGENT_LABEL,
      plistPath: menubarPlistPath,
      installed: menubarInstalled,
      loaded:
        useLaunchctl && menubarInstalled ? launchctlIsLoaded(MENUBAR_LAUNCH_AGENT_LABEL) : null,
    },
  };
}
