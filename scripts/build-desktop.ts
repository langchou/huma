import { createHash } from "node:crypto";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const DESKTOP_DIR = join(ROOT, "apps", "desktop");
const TAURI_DIR = join(DESKTOP_DIR, "src-tauri");
const RESOURCES_BIN_DIR = join(TAURI_DIR, "resources", "bin");
const BUILD_BINARY_SCRIPT_PATH = join(ROOT, "scripts", "build-binary.ts");

export type DesktopPlatform = "darwin" | "win32" | "linux";
export type DesktopArch = "arm64" | "x64";

export interface DesktopTargetSpec {
  readonly platform: DesktopPlatform;
  readonly arch: DesktopArch;
  readonly rustTarget: string;
  readonly bunTarget: string;
  readonly cliBinaryName: "huma" | "huma.exe";
  readonly tauriBundles: readonly string[];
  readonly expectedArtifacts: readonly string[];
}

export interface BuildDesktopOptions {
  readonly platform: DesktopPlatform;
  readonly arch: DesktopArch;
  readonly version: string;
  readonly outDir: string;
  readonly cliBin?: string;
  readonly rustTargetOverride?: string;
  readonly skipFrontend?: boolean;
  readonly noDmg?: boolean;
}

export interface BuildDesktopResult {
  readonly platform: DesktopPlatform;
  readonly arch: DesktopArch;
  readonly version: string;
  readonly rustTarget: string;
  readonly outDir: string;
  readonly artifacts: readonly string[];
  readonly appBundlePath?: string;
  readonly checksumsPath?: string;
}

interface NotarizationConfig {
  readonly signIdentity: string;
  readonly notaryProfile?: string;
  readonly appleId?: string;
  readonly teamId?: string;
  readonly appPassword?: string;
}

function compareAscii(a: string, b: string): number {
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
}

export function normalizeDesktopPlatform(raw?: string): DesktopPlatform {
  const candidate = (raw ?? process.platform).trim().toLowerCase();
  if (candidate === "darwin" || candidate === "macos" || candidate === "osx") {
    return "darwin";
  }
  if (candidate === "win32" || candidate === "windows" || candidate === "win") {
    return "win32";
  }
  if (candidate === "linux") {
    return "linux";
  }
  throw new Error(
    `Unsupported desktop platform "${raw}". Expected "darwin", "win32", or "linux".`,
  );
}

export function normalizeDesktopArch(raw?: string): DesktopArch {
  const candidate = (raw ?? process.arch).trim().toLowerCase();
  if (candidate === "arm64" || candidate === "aarch64") {
    return "arm64";
  }
  if (candidate === "x64" || candidate === "x86_64" || candidate === "amd64") {
    return "x64";
  }
  throw new Error(`Unsupported desktop architecture "${raw}". Expected "arm64" or "x64".`);
}

export function resolveDesktopTarget(
  platform: DesktopPlatform,
  arch: DesktopArch,
): DesktopTargetSpec {
  if (platform === "darwin" && arch === "arm64") {
    return {
      platform,
      arch,
      rustTarget: "aarch64-apple-darwin",
      bunTarget: "bun-darwin-arm64",
      cliBinaryName: "huma",
      tauriBundles: ["app"],
      expectedArtifacts: ["Huma-darwin-arm64.dmg", "Huma-darwin-arm64.zip"],
    };
  }
  if (platform === "darwin" && arch === "x64") {
    return {
      platform,
      arch,
      rustTarget: "x86_64-apple-darwin",
      bunTarget: "bun-darwin-x64",
      cliBinaryName: "huma",
      tauriBundles: ["app"],
      expectedArtifacts: ["Huma-darwin-x64.dmg", "Huma-darwin-x64.zip"],
    };
  }
  if (platform === "win32" && arch === "x64") {
    return {
      platform,
      arch,
      rustTarget: "x86_64-pc-windows-msvc",
      bunTarget: "bun-windows-x64",
      cliBinaryName: "huma.exe",
      tauriBundles: ["nsis"],
      expectedArtifacts: ["Huma-windows-x64-setup.exe"],
    };
  }
  if (platform === "linux" && arch === "x64") {
    return {
      platform,
      arch,
      rustTarget: "x86_64-unknown-linux-gnu",
      bunTarget: "bun-linux-x64",
      cliBinaryName: "huma",
      tauriBundles: ["appimage", "deb"],
      expectedArtifacts: ["Huma-linux-x64.AppImage", "Huma-linux-x64.deb"],
    };
  }

  throw new Error(
    `Unsupported desktop build target "${platform}-${arch}". Supported targets: darwin-arm64, darwin-x64, win32-x64, linux-x64.`,
  );
}

export function computeDirectorySizeBytes(dir: string): number {
  let total = 0;
  for (const entry of readdirSync(dir)) {
    const fullPath = join(dir, entry);
    const st = lstatSync(fullPath);
    if (st.isSymbolicLink()) {
      continue;
    }
    if (st.isDirectory()) {
      total += computeDirectorySizeBytes(fullPath);
    } else if (st.isFile()) {
      total += st.size;
    }
  }
  return total;
}

export function computeExplicitDmgSizeMb(bundleBytes: number): number {
  const bundleMb = Math.ceil(bundleBytes / (1024 * 1024));
  // Generous filesystem + metadata headroom avoids ENOSPC during macOS hdiutil create
  return Math.max(bundleMb + 64, 96);
}

export function resolveTauriBundleDir(tauriDir: string, rustTarget: string): string {
  const targetSpecific = join(tauriDir, "target", rustTarget, "release", "bundle");
  if (existsSync(targetSpecific)) {
    return targetSpecific;
  }
  const defaultBundleDir = join(tauriDir, "target", "release", "bundle");
  if (existsSync(defaultBundleDir)) {
    return defaultBundleDir;
  }
  throw new Error(
    `Tauri bundle directory was not found at ${targetSpecific} (or ${defaultBundleDir}).`,
  );
}

function readPackageVersion(): string {
  const pkg = JSON.parse(readFileSync(join(ROOT, "package.json"), "utf-8")) as { version?: string };
  return pkg.version?.trim() || "0.0.0";
}

function normalizeVersion(raw?: string): string {
  const value = (raw ?? readPackageVersion()).trim().replace(/^[vV]/, "");
  if (!value) {
    throw new Error("Version string cannot be empty.");
  }
  return value;
}

function parseArg(argv: readonly string[], name: string): string | undefined {
  const prefix = `--${name}=`;
  for (let i = 2; i < argv.length; i += 1) {
    const arg = argv[i]!;
    if (arg.startsWith(prefix)) {
      return arg.slice(prefix.length);
    }
    if (arg === `--${name}` && i + 1 < argv.length) {
      return argv[i + 1];
    }
  }
  return undefined;
}

function hasFlag(argv: readonly string[], name: string): boolean {
  return argv.slice(2).includes(`--${name}`);
}

function runChecked(
  cmd: string[],
  label: string,
  options?: {
    cwd?: string;
    inheritOutput?: boolean;
    env?: Record<string, string | undefined>;
  },
): string {
  const proc = Bun.spawnSync(cmd, {
    cwd: options?.cwd ?? ROOT,
    stdin: "ignore",
    stdout: options?.inheritOutput ? "inherit" : "pipe",
    stderr: options?.inheritOutput ? "inherit" : "pipe",
    env: options?.env ?? process.env,
  });
  if (proc.exitCode !== 0) {
    const stderr = options?.inheritOutput ? "" : (proc.stderr?.toString().trim() ?? "");
    const stdout = options?.inheritOutput ? "" : (proc.stdout?.toString().trim() ?? "");
    const detail = stderr || stdout;
    throw new Error(
      `${label} failed (exit ${proc.exitCode})${detail ? `:\n${detail}` : "."}`,
    );
  }
  return options?.inheritOutput ? "" : (proc.stdout?.toString() ?? "");
}

function resolveTool(name: string, preferredPath?: string): string {
  if (preferredPath && existsSync(preferredPath)) {
    return preferredPath;
  }
  const found = Bun.which(name);
  if (!found) {
    throw new Error(`Required build tool "${name}" was not found in PATH.`);
  }
  return found;
}

function computeFileSha256(filePath: string): string {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex").toLowerCase();
}

function readSigningAndNotarizationConfig(
  env: Record<string, string | undefined> = process.env,
): NotarizationConfig | null {
  const signIdentity = env.MACOS_SIGN_IDENTITY?.trim();
  if (!signIdentity) {
    return null;
  }
  const notaryProfile = env.APPLE_NOTARY_PROFILE?.trim() || undefined;
  const appleId = env.APPLE_ID?.trim() || undefined;
  const teamId = env.APPLE_TEAM_ID?.trim() || undefined;
  const appPassword =
    env.APPLE_APP_PASSWORD?.trim() || env.APPLE_APP_SPECIFIC_PASSWORD?.trim() || undefined;
  return {
    signIdentity,
    notaryProfile,
    appleId,
    teamId,
    appPassword,
  };
}

function hasNotarizationCredentials(cfg: NotarizationConfig | null): cfg is NotarizationConfig {
  if (!cfg) return false;
  if (cfg.notaryProfile) return true;
  return Boolean(cfg.appleId && cfg.teamId && cfg.appPassword);
}

function stapleWithRetry(xcrun: string, targetPath: string, label: string): boolean {
  const maxAttempts = 5;
  for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
    const proc = Bun.spawnSync([xcrun, "stapler", "staple", targetPath], {
      cwd: ROOT,
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    if (proc.exitCode === 0) {
      return true;
    }
    const detail = (proc.stderr?.toString().trim() || proc.stdout?.toString().trim() || "").slice(
      0,
      300,
    );
    if (attempt >= maxAttempts) {
      console.warn(
        `      Warning: xcrun stapler staple (${label}) failed after ${maxAttempts} attempts (shipping unstapled; codesign remains valid): ${detail}`,
      );
      return false;
    }
    console.warn(
      `      xcrun stapler staple (${label}) attempt ${attempt}/${maxAttempts} failed; retrying in ${attempt * 3}s...`,
    );
    Bun.sleepSync(attempt * 3_000);
  }
  return false;
}

function findSingleMatchingFile(dir: string, predicate: (name: string) => boolean, label: string): string {
  if (!existsSync(dir)) {
    throw new Error(`Expected Tauri ${label} directory not found: ${dir}`);
  }
  const matches = readdirSync(dir)
    .filter((entry) => predicate(entry))
    .sort(compareAscii);
  if (matches.length === 0) {
    throw new Error(`No ${label} artifact found in ${dir}.`);
  }
  return join(dir, matches[0]!);
}

function buildCliSidecar(spec: DesktopTargetSpec, cliBin?: string): string {
  mkdirSync(RESOURCES_BIN_DIR, { recursive: true });
  const otherBinName = spec.cliBinaryName === "huma" ? "huma.exe" : "huma";
  rmSync(join(RESOURCES_BIN_DIR, otherBinName), { force: true });

  const sidecarPath = join(RESOURCES_BIN_DIR, spec.cliBinaryName);
  rmSync(sidecarPath, { force: true });

  if (cliBin) {
    const resolvedCliBin = resolve(ROOT, cliBin);
    if (!existsSync(resolvedCliBin)) {
      throw new Error(`Provided --cli-bin does not exist: ${resolvedCliBin}`);
    }
    copyFileSync(resolvedCliBin, sidecarPath);
  } else {
    runChecked(
      [
        process.execPath,
        "run",
        BUILD_BINARY_SCRIPT_PATH,
        `--target=${spec.bunTarget}`,
        `--outfile=${sidecarPath}`,
      ],
      `build-binary.ts (${spec.bunTarget})`,
      { inheritOutput: true },
    );
  }

  if (spec.platform !== "win32") {
    chmodSync(sidecarPath, 0o755);
  }
  return sidecarPath;
}

function buildDesktopFrontend(): void {
  if (!existsSync(join(DESKTOP_DIR, "package.json"))) {
    throw new Error(`Desktop frontend package.json not found at ${join(DESKTOP_DIR, "package.json")}`);
  }

  const frozenInstall = Bun.spawnSync([process.execPath, "install", "--frozen-lockfile"], {
    cwd: DESKTOP_DIR,
    stdin: "ignore",
    stdout: "inherit",
    stderr: "inherit",
  });
  if (frozenInstall.exitCode !== 0) {
    runChecked([process.execPath, "install"], "bun install (apps/desktop)", {
      cwd: DESKTOP_DIR,
      inheritOutput: true,
    });
  }

  runChecked([process.execPath, "run", "build"], "bun run build (apps/desktop)", {
    cwd: DESKTOP_DIR,
    inheritOutput: true,
  });

  const distDir = join(DESKTOP_DIR, "dist");
  if (!existsSync(distDir) || readdirSync(distDir).length === 0) {
    throw new Error(`Desktop frontend build did not produce expected output in ${distDir}.`);
  }
}

function invokeTauriBuild(params: {
  readonly spec: DesktopTargetSpec;
  readonly rustTarget: string;
  readonly version: string;
  readonly stagingRoot: string;
}): void {
  const versionConfigPath = join(params.stagingRoot, "tauri-version-override.json");
  writeFileSync(
    versionConfigPath,
    `${JSON.stringify({ version: params.version, build: { beforeBuildCommand: "" } }, null, 2)}\n`,
    "utf-8",
  );

  const tauriArgs = [
    "build",
    "--target",
    params.rustTarget,
    "--bundles",
    params.spec.tauriBundles.join(","),
    "--config",
    versionConfigPath,
  ];

  // Clean env: avoid double-signing on macOS before our inside-out Bun JIT signing step,
  // and default NO_STRIP=true on Linux to avoid Ubuntu 24.04 linuxdeploy RELR strip failures.
  const childEnv: Record<string, string | undefined> = { ...process.env };
  if (params.spec.platform === "darwin") {
    delete childEnv.APPLE_SIGNING_IDENTITY;
  }
  if (params.spec.platform === "linux" && childEnv.NO_STRIP === undefined) {
    childEnv.NO_STRIP = "true";
  }

  const localTauriBin =
    params.spec.platform === "win32"
      ? join(DESKTOP_DIR, "node_modules", ".bin", "tauri.exe")
      : join(DESKTOP_DIR, "node_modules", ".bin", "tauri");
  const localTauriCmd = join(DESKTOP_DIR, "node_modules", ".bin", "tauri.cmd");

  if (existsSync(localTauriBin)) {
    runChecked([localTauriBin, ...tauriArgs], `tauri build (${params.rustTarget})`, {
      cwd: DESKTOP_DIR,
      inheritOutput: true,
      env: childEnv,
    });
    return;
  }

  if (params.spec.platform === "win32" && existsSync(localTauriCmd)) {
    runChecked(["cmd", "/c", localTauriCmd, ...tauriArgs], `tauri build (${params.rustTarget})`, {
      cwd: DESKTOP_DIR,
      inheritOutput: true,
      env: childEnv,
    });
    return;
  }

  const cargoBin = Bun.which("cargo");
  if (cargoBin) {
    const probe = Bun.spawnSync([cargoBin, "tauri", "--version"], {
      cwd: DESKTOP_DIR,
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    if (probe.exitCode === 0) {
      runChecked([cargoBin, "tauri", ...tauriArgs], `cargo tauri build (${params.rustTarget})`, {
        cwd: DESKTOP_DIR,
        inheritOutput: true,
        env: childEnv,
      });
      return;
    }
  }

  runChecked(
    [process.execPath, "x", "@tauri-apps/cli", ...tauriArgs],
    `bunx @tauri-apps/cli build (${params.rustTarget})`,
    {
      cwd: DESKTOP_DIR,
      inheritOutput: true,
      env: childEnv,
    },
  );
}

function packageMacOsArtifacts(params: {
  readonly spec: DesktopTargetSpec;
  readonly bundleDir: string;
  readonly outDir: string;
  readonly stagingRoot: string;
  readonly sidecarPath: string;
  readonly noDmg: boolean;
}): { readonly appBundlePath: string; readonly artifacts: string[]; readonly checksumsPath: string } {
  const codesign = resolveTool("codesign", "/usr/bin/codesign");
  const ditto = resolveTool("ditto", "/usr/bin/ditto");
  const hdiutil = params.noDmg ? null : resolveTool("hdiutil", "/usr/bin/hdiutil");

  const macosBundleDir = join(params.bundleDir, "macos");
  const builtAppPath = existsSync(join(macosBundleDir, "Huma.app"))
    ? join(macosBundleDir, "Huma.app")
    : findSingleMatchingFile(macosBundleDir, (name) => name.endsWith(".app"), "macOS .app bundle");

  const appBundlePath = join(params.outDir, "Huma.app");
  rmSync(appBundlePath, { recursive: true, force: true });
  runChecked([ditto, builtAppPath, appBundlePath], "ditto stage built Huma.app");

  // Ensure bundled CLI is present at Contents/Resources/bin/huma with 0755 permissions
  const resourcesBinDir = join(appBundlePath, "Contents", "Resources", "bin");
  const bundledCliPath = join(resourcesBinDir, "huma");
  if (!existsSync(bundledCliPath)) {
    mkdirSync(resourcesBinDir, { recursive: true });
    const nestedCandidate = join(
      appBundlePath,
      "Contents",
      "Resources",
      "resources",
      "bin",
      "huma",
    );
    const sourceCli = existsSync(nestedCandidate) ? nestedCandidate : params.sidecarPath;
    copyFileSync(sourceCli, bundledCliPath);
  }
  rmSync(join(resourcesBinDir, ".gitkeep"), { force: true });
  chmodSync(bundledCliPath, 0o755);

  if (existsSync("/usr/bin/xattr")) {
    Bun.spawnSync(["/usr/bin/xattr", "-cr", appBundlePath], {
      stdin: "ignore",
      stdout: "ignore",
      stderr: "ignore",
    });
  }

  // Sign inside-out (Developer ID with Bun JIT entitlements if MACOS_SIGN_IDENTITY set, else ad-hoc)
  const signingConfig = readSigningAndNotarizationConfig();
  if (signingConfig) {
    console.log(
      `[4/5] Signing Huma.app with Developer ID ("${signingConfig.signIdentity}") and verifying...`,
    );
    const bunEntitlementsPath = join(params.stagingRoot, "bun-cli.entitlements.plist");
    writeFileSync(
      bunEntitlementsPath,
      [
        '<?xml version="1.0" encoding="UTF-8"?>',
        '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">',
        '<plist version="1.0">',
        "<dict>",
        "  <key>com.apple.security.cs.allow-jit</key>",
        "  <true/>",
        "  <key>com.apple.security.cs.allow-unsigned-executable-memory</key>",
        "  <true/>",
        "  <key>com.apple.security.cs.disable-library-validation</key>",
        "  <true/>",
        "</dict>",
        "</plist>",
        "",
      ].join("\n"),
      "utf-8",
    );
    runChecked(
      [
        codesign,
        "--force",
        "--options",
        "runtime",
        "--timestamp",
        "--entitlements",
        bunEntitlementsPath,
        "--sign",
        signingConfig.signIdentity,
        bundledCliPath,
      ],
      "codesign bundled huma CLI (Developer ID)",
    );
    runChecked(
      [
        codesign,
        "--force",
        "--options",
        "runtime",
        "--timestamp",
        "--sign",
        signingConfig.signIdentity,
        appBundlePath,
      ],
      "codesign Huma.app (Developer ID)",
    );
  } else {
    console.log("[4/5] Ad-hoc signing and verifying Huma.app (inside-out)...");
    runChecked([codesign, "--force", "--sign", "-", bundledCliPath], "codesign bundled huma CLI");
    runChecked([codesign, "--force", "--sign", "-", appBundlePath], "codesign Huma.app");
  }
  runChecked(
    [codesign, "--verify", "--deep", "--strict", appBundlePath],
    "codesign --verify Huma.app",
  );

  // Package standardized ZIP + DMG
  const zipPath = join(params.outDir, `Huma-darwin-${params.spec.arch}.zip`);
  rmSync(zipPath, { force: true });
  console.log(`[5/5] Packaging ${zipPath}...`);
  runChecked(
    [ditto, "-c", "-k", "--sequesterRsrc", "--keepParent", appBundlePath, zipPath],
    "ditto zip packaging",
  );

  let dmgPath: string | null = null;
  if (!params.noDmg && hdiutil) {
    dmgPath = join(params.outDir, `Huma-darwin-${params.spec.arch}.dmg`);
    rmSync(dmgPath, { force: true });

    const dmgStagingDir = join(params.stagingRoot, "dmg-root");
    mkdirSync(dmgStagingDir, { recursive: true });
    runChecked([ditto, appBundlePath, join(dmgStagingDir, "Huma.app")], "ditto stage Huma.app for DMG");
    symlinkSync("/Applications", join(dmgStagingDir, "Applications"));

    const explicitSizeMb = computeExplicitDmgSizeMb(computeDirectorySizeBytes(dmgStagingDir));
    console.log(`      Packaging ${dmgPath} (explicit size ${explicitSizeMb}m)...`);
    const maxDmgAttempts = 5;
    for (let attempt = 1; attempt <= maxDmgAttempts; attempt += 1) {
      rmSync(dmgPath, { force: true });
      try {
        runChecked(
          [
            hdiutil,
            "create",
            "-volname",
            "Huma",
            "-srcfolder",
            dmgStagingDir,
            "-size",
            `${explicitSizeMb}m`,
            "-fs",
            "HFS+",
            "-ov",
            "-format",
            "UDZO",
            dmgPath,
          ],
          "hdiutil create DMG",
        );
        break;
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        const isBusy = /Resource busy/i.test(message);
        if (!isBusy || attempt >= maxDmgAttempts) {
          throw err;
        }
        console.warn(
          `      hdiutil create hit transient Resource busy (attempt ${attempt}/${maxDmgAttempts}); retrying in ${attempt * 2}s...`,
        );
        Bun.sleepSync(attempt * 2_000);
      }
    }
    runChecked([hdiutil, "verify", dmgPath], "hdiutil verify DMG");
    if (signingConfig?.signIdentity) {
      console.log(`      Signing ${dmgPath} with Developer ID...`);
      runChecked(
        [codesign, "--force", "--timestamp", "--sign", signingConfig.signIdentity, dmgPath],
        "codesign DMG (Developer ID)",
      );
      runChecked(
        [codesign, "--verify", "--verbose=2", dmgPath],
        "codesign --verify DMG",
      );
    }
  }

  // Optional Apple notarization & stapling
  if (hasNotarizationCredentials(signingConfig)) {
    const xcrun = resolveTool("xcrun", "/usr/bin/xcrun");
    const notaryTarget = dmgPath ?? zipPath;
    console.log(`      Submitting ${notaryTarget} to Apple notarytool (--wait --timeout 30m)...`);
    const notaryArgs = [xcrun, "notarytool", "submit", notaryTarget, "--wait", "--timeout", "30m"];
    if (signingConfig.notaryProfile) {
      notaryArgs.push("--keychain-profile", signingConfig.notaryProfile);
    } else {
      notaryArgs.push(
        "--apple-id",
        signingConfig.appleId!,
        "--team-id",
        signingConfig.teamId!,
        "--password",
        signingConfig.appPassword!,
      );
    }
    runChecked(notaryArgs, "xcrun notarytool submit", { inheritOutput: true });

    const appStapled = stapleWithRetry(xcrun, appBundlePath, "Huma.app");
    if (dmgPath) {
      stapleWithRetry(xcrun, dmgPath, "Huma.dmg");
    }
    if (appStapled) {
      rmSync(zipPath, { force: true });
      runChecked(
        [ditto, "-c", "-k", "--sequesterRsrc", "--keepParent", appBundlePath, zipPath],
        "ditto re-package stapled zip",
      );
    }
    runChecked(
      [codesign, "--verify", "--deep", "--strict", appBundlePath],
      "codesign --verify post-notarization Huma.app",
    );
  }

  const producedPaths = [...(dmgPath ? [dmgPath] : []), zipPath].sort((a, b) =>
    compareAscii(basename(a), basename(b)),
  );
  const checksumsPath = join(params.outDir, "checksums-macos-app.txt");
  const checksumLines = producedPaths.map((p) => `${computeFileSha256(p)}  ${basename(p)}`);
  writeFileSync(checksumsPath, `${checksumLines.join("\n")}\n`, "utf-8");

  return {
    appBundlePath,
    artifacts: producedPaths,
    checksumsPath,
  };
}

function packageWindowsArtifacts(params: {
  readonly spec: DesktopTargetSpec;
  readonly bundleDir: string;
  readonly outDir: string;
}): string[] {
  const nsisDir = join(params.bundleDir, "nsis");
  const setupExe = findSingleMatchingFile(
    nsisDir,
    (name) => name.toLowerCase().endsWith("-setup.exe") || name.toLowerCase().endsWith(".exe"),
    "Windows NSIS installer",
  );
  const destPath = join(params.outDir, `Huma-windows-${params.spec.arch}-setup.exe`);
  copyFileSync(setupExe, destPath);
  if (statSync(destPath).size === 0) {
    throw new Error(`Copied Windows installer is empty: ${destPath}`);
  }
  return [destPath];
}

function packageLinuxArtifacts(params: {
  readonly spec: DesktopTargetSpec;
  readonly bundleDir: string;
  readonly outDir: string;
}): string[] {
  const appImageSrc = findSingleMatchingFile(
    join(params.bundleDir, "appimage"),
    (name) => name.endsWith(".AppImage"),
    "Linux AppImage",
  );
  const debSrc = findSingleMatchingFile(
    join(params.bundleDir, "deb"),
    (name) => name.endsWith(".deb"),
    "Linux .deb package",
  );

  const appImageDest = join(params.outDir, `Huma-linux-${params.spec.arch}.AppImage`);
  const debDest = join(params.outDir, `Huma-linux-${params.spec.arch}.deb`);
  copyFileSync(appImageSrc, appImageDest);
  chmodSync(appImageDest, 0o755);
  copyFileSync(debSrc, debDest);

  for (const artifact of [appImageDest, debDest]) {
    if (statSync(artifact).size === 0) {
      throw new Error(`Copied Linux desktop artifact is empty: ${artifact}`);
    }
  }
  return [appImageDest, debDest];
}

export function buildDesktopApp(options: BuildDesktopOptions): BuildDesktopResult {
  const spec = resolveDesktopTarget(options.platform, options.arch);
  const rustTarget = options.rustTargetOverride?.trim() || spec.rustTarget;

  if (process.platform !== spec.platform) {
    throw new Error(
      `build-desktop.ts for "${spec.platform}-${spec.arch}" must run on host OS "${spec.platform}" (current host: "${process.platform}").`,
    );
  }

  const outDir = resolve(ROOT, options.outDir);
  mkdirSync(outDir, { recursive: true });

  const stagingRoot = mkdtempSync(join(tmpdir(), `huma-desktop-${spec.platform}-${spec.arch}-`));
  try {
    console.log(
      `[1/5] Building standalone huma CLI sidecar (${spec.bunTarget} -> ${spec.cliBinaryName})...`,
    );
    const sidecarPath = buildCliSidecar(spec, options.cliBin);

    if (options.skipFrontend) {
      console.log("[2/5] Skipping desktop frontend build (--skip-frontend).");
    } else {
      console.log("[2/5] Installing dependencies and building apps/desktop frontend...");
      buildDesktopFrontend();
    }

    console.log(
      `[3/5] Running Tauri bundler (target=${rustTarget}, bundles=${spec.tauriBundles.join(",")}, version=${options.version})...`,
    );
    invokeTauriBuild({
      spec,
      rustTarget,
      version: options.version,
      stagingRoot,
    });

    const bundleDir = resolveTauriBundleDir(TAURI_DIR, rustTarget);

    if (spec.platform === "darwin") {
      const macResult = packageMacOsArtifacts({
        spec,
        bundleDir,
        outDir,
        stagingRoot,
        sidecarPath,
        noDmg: Boolean(options.noDmg),
      });
      console.log(
        `Built Huma Desktop v${options.version} (${spec.platform}-${spec.arch}): ${macResult.artifacts.map((p) => basename(p)).join(", ")}`,
      );
      return {
        platform: spec.platform,
        arch: spec.arch,
        version: options.version,
        rustTarget,
        outDir,
        artifacts: macResult.artifacts,
        appBundlePath: macResult.appBundlePath,
        checksumsPath: macResult.checksumsPath,
      };
    }

    if (spec.platform === "win32") {
      console.log("[4/5] Staging standardized Windows NSIS installer...");
      const artifacts = packageWindowsArtifacts({ spec, bundleDir, outDir });
      console.log(
        `[5/5] Built Huma Desktop v${options.version} (${spec.platform}-${spec.arch}): ${artifacts.map((p) => basename(p)).join(", ")}`,
      );
      return {
        platform: spec.platform,
        arch: spec.arch,
        version: options.version,
        rustTarget,
        outDir,
        artifacts,
      };
    }

    console.log("[4/5] Staging standardized Linux AppImage and .deb packages...");
    const artifacts = packageLinuxArtifacts({ spec, bundleDir, outDir });
    console.log(
      `[5/5] Built Huma Desktop v${options.version} (${spec.platform}-${spec.arch}): ${artifacts.map((p) => basename(p)).join(", ")}`,
    );
    return {
      platform: spec.platform,
      arch: spec.arch,
      version: options.version,
      rustTarget,
      outDir,
      artifacts,
    };
  } finally {
    rmSync(stagingRoot, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const platform = normalizeDesktopPlatform(parseArg(process.argv, "platform"));
  const arch = normalizeDesktopArch(parseArg(process.argv, "arch"));
  const version = normalizeVersion(parseArg(process.argv, "version"));
  const outDir = parseArg(process.argv, "out-dir") ?? join("dist", `desktop-${platform}-${arch}`);
  const cliBin = parseArg(process.argv, "cli-bin");
  const rustTargetOverride = parseArg(process.argv, "target");
  const skipFrontend = hasFlag(process.argv, "skip-frontend");
  const noDmg = hasFlag(process.argv, "no-dmg");

  buildDesktopApp({
    platform,
    arch,
    version,
    outDir,
    cliBin,
    rustTargetOverride,
    skipFrontend,
    noDmg,
  });
}
