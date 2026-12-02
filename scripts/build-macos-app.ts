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
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const APP_SOURCE_DIR = join(ROOT, "apps", "menubar-macos");
const SWIFT_SOURCES_DIR = join(APP_SOURCE_DIR, "Sources", "HumaBar");
const INFO_PLIST_TEMPLATE_PATH = join(APP_SOURCE_DIR, "Info.plist");
const ICON_GEN_SCRIPT_PATH = join(APP_SOURCE_DIR, "scripts", "generate-icon.swift");
const CANONICAL_LOGO_PATH = join(ROOT, "assets", "logo.png");
const BUILD_BINARY_SCRIPT_PATH = join(ROOT, "scripts", "build-binary.ts");

function collectSwiftSourceFiles(dir: string): string[] {
  const files = readdirSync(dir)
    .filter((entry) => entry.endsWith(".swift"))
    .sort()
    .map((entry) => join(dir, entry));
  if (files.length === 0) {
    throw new Error(`No Swift source files found under ${dir}.`);
  }
  return files;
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
  // Add generous filesystem & metadata headroom to avoid macOS Intel/arm64 ENOSPC on hdiutil create
  return Math.max(bundleMb + 64, 96);
}

interface NotarizationConfig {
  readonly signIdentity: string;
  readonly notaryProfile?: string;
  readonly appleId?: string;
  readonly teamId?: string;
  readonly appPassword?: string;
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

export type MacOsArch = "arm64" | "x64";

export interface BuildMacOsAppOptions {
  readonly arch: MacOsArch;
  readonly version: string;
  readonly outDir: string;
  readonly cliBin?: string;
  readonly noDmg: boolean;
}

export interface BuildMacOsAppResult {
  readonly arch: MacOsArch;
  readonly version: string;
  readonly appBundlePath: string;
  readonly zipPath: string;
  readonly dmgPath: string | null;
}

function xmlEscape(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&apos;");
}

function readPackageVersion(): string {
  const pkg = JSON.parse(readFileSync(join(ROOT, "package.json"), "utf-8")) as { version?: string };
  return pkg.version?.trim() || "0.0.0";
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

function normalizeArch(raw?: string): MacOsArch {
  const candidate = (raw ?? process.arch).trim().toLowerCase();
  if (candidate === "arm64" || candidate === "aarch64") {
    return "arm64";
  }
  if (candidate === "x64" || candidate === "x86_64" || candidate === "amd64") {
    return "x64";
  }
  throw new Error(`Unsupported macOS architecture "${raw}". Expected "arm64" or "x64".`);
}

function normalizeVersion(raw?: string): string {
  const value = (raw ?? readPackageVersion()).trim().replace(/^[vV]/, "");
  if (!value) {
    throw new Error("Version string cannot be empty.");
  }
  return value;
}

function runChecked(
  cmd: string[],
  label: string,
  options?: { cwd?: string; inheritOutput?: boolean },
): string {
  const proc = Bun.spawnSync(cmd, {
    cwd: options?.cwd ?? ROOT,
    stdin: "ignore",
    stdout: options?.inheritOutput ? "inherit" : "pipe",
    stderr: options?.inheritOutput ? "inherit" : "pipe",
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
    throw new Error(`Required macOS build tool "${name}" was not found in PATH.`);
  }
  return found;
}

export function buildMacOsApp(options: BuildMacOsAppOptions): BuildMacOsAppResult {
  if (process.platform !== "darwin") {
    throw new Error(
      `build-macos-app.ts must run on macOS (current platform: ${process.platform}).`,
    );
  }

  const swiftc = resolveTool("swiftc", "/usr/bin/swiftc");
  const swift = resolveTool("swift", "/usr/bin/swift");
  resolveTool("iconutil", "/usr/bin/iconutil");
  const codesign = resolveTool("codesign", "/usr/bin/codesign");
  const ditto = resolveTool("ditto", "/usr/bin/ditto");
  const plutil = resolveTool("plutil", "/usr/bin/plutil");
  const hdiutil = options.noDmg ? null : resolveTool("hdiutil", "/usr/bin/hdiutil");

  const outDir = resolve(ROOT, options.outDir);
  mkdirSync(outDir, { recursive: true });

  const appBundlePath = join(outDir, "Huma.app");
  const contentsDir = join(appBundlePath, "Contents");
  const macOsDir = join(contentsDir, "MacOS");
  const resourcesDir = join(contentsDir, "Resources");
  const resourcesBinDir = join(resourcesDir, "bin");
  const appExecutablePath = join(macOsDir, "Huma");
  const bundledCliPath = join(resourcesBinDir, "huma");
  const infoPlistPath = join(contentsDir, "Info.plist");
  const appIconPath = join(resourcesDir, "AppIcon.icns");

  const swiftTarget =
    options.arch === "arm64" ? "arm64-apple-macos13.0" : "x86_64-apple-macos13.0";
  const bunTarget = options.arch === "arm64" ? "bun-darwin-arm64" : "bun-darwin-x64";

  // Clean previous bundle in outDir
  rmSync(appBundlePath, { recursive: true, force: true });
  mkdirSync(macOsDir, { recursive: true });
  mkdirSync(resourcesBinDir, { recursive: true });

  const stagingRoot = mkdtempSync(join(tmpdir(), `huma-macos-app-${options.arch}-`));
  try {
    // 1. Compile all Swift AppKit Menu Bar sources for target arch
    const swiftSources = collectSwiftSourceFiles(SWIFT_SOURCES_DIR);
    console.log(
      `[1/6] Compiling Huma.app Swift binary (${swiftTarget}, ${swiftSources.length} source files)...`,
    );
    runChecked(
      [
        swiftc,
        "-O",
        "-target",
        swiftTarget,
        "-framework",
        "AppKit",
        "-framework",
        "CoreGraphics",
        ...swiftSources,
        "-o",
        appExecutablePath,
      ],
      `swiftc (${swiftTarget})`,
    );
    chmodSync(appExecutablePath, 0o755);

    // 2. Render Info.plist with version placeholders substituted
    console.log(`[2/6] Writing Info.plist (version ${options.version})...`);
    const plistTemplate = readFileSync(INFO_PLIST_TEMPLATE_PATH, "utf-8");
    const escapedVersion = xmlEscape(options.version);
    const renderedPlist = plistTemplate
      .replaceAll("__HUMA_VERSION__", escapedVersion)
      .replaceAll("__HUMA_BUILD_VERSION__", escapedVersion);
    writeFileSync(infoPlistPath, renderedPlist, "utf-8");
    runChecked([plutil, "-lint", infoPlistPath], "plutil -lint Info.plist");

    // 3. Generate native AppIcon.icns and MenuBarIcon{,@2x,@3x}.png from assets/logo.png
    console.log("[3/6] Generating native AppIcon.icns and Menu Bar template icons...");
    if (!existsSync(CANONICAL_LOGO_PATH)) {
      throw new Error(`Canonical Huma logo not found at ${CANONICAL_LOGO_PATH}`);
    }
    runChecked(
      [
        swift,
        ICON_GEN_SCRIPT_PATH,
        "--logo",
        CANONICAL_LOGO_PATH,
        "--out",
        appIconPath,
        "--menubar-dir",
        resourcesDir,
      ],
      "generate-icon.swift",
    );
    for (const requiredResource of [
      appIconPath,
      join(resourcesDir, "MenuBarIcon.png"),
      join(resourcesDir, "MenuBarIcon@2x.png"),
      join(resourcesDir, "MenuBarIcon@3x.png"),
    ]) {
      if (!existsSync(requiredResource)) {
        throw new Error(`Expected generated macOS app icon asset missing: ${requiredResource}`);
      }
    }

    // 4. Bundle target-arch standalone `huma` CLI binary inside Contents/Resources/bin/huma
    console.log(`[4/6] Bundling standalone huma CLI (${bunTarget})...`);
    if (options.cliBin) {
      const resolvedCliBin = resolve(ROOT, options.cliBin);
      if (!existsSync(resolvedCliBin)) {
        throw new Error(`Provided --cli-bin does not exist: ${resolvedCliBin}`);
      }
      copyFileSync(resolvedCliBin, bundledCliPath);
    } else {
      runChecked(
        [
          process.execPath,
          "run",
          BUILD_BINARY_SCRIPT_PATH,
          `--target=${bunTarget}`,
          `--outfile=${bundledCliPath}`,
        ],
        `build-binary.ts (${bunTarget})`,
        { inheritOutput: true },
      );
    }
    chmodSync(bundledCliPath, 0o755);

    // 5. Sign Huma.app (Developer ID with hardened runtime if MACOS_SIGN_IDENTITY set, else ad-hoc) and verify
    const signingConfig = readSigningAndNotarizationConfig();
    if (signingConfig) {
      console.log(
        `[5/6] Signing Huma.app with Developer ID ("${signingConfig.signIdentity}") and verifying...`,
      );
    } else {
      console.log("[5/6] Ad-hoc signing and verifying Huma.app...");
    }
    if (existsSync("/usr/bin/xattr")) {
      // Clear any Finder/quarantine xattrs that can break codesign
      Bun.spawnSync(["/usr/bin/xattr", "-cr", appBundlePath], {
        stdin: "ignore",
        stdout: "ignore",
        stderr: "ignore",
      });
    }
    if (signingConfig) {
      // Bun standalone executables use JavaScriptCore JIT and require minimal hardened-runtime
      // JIT entitlements ONLY when signed with Developer ID (--options runtime).
      // Sign inside-out (bundled CLI first with entitlements, then outer Huma.app WITHOUT --deep
      // so the nested CLI's entitlements are preserved).
      const bunEntitlementsPath = join(stagingRoot, "bun-cli.entitlements.plist");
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
      runChecked([codesign, "--force", "--sign", "-", bundledCliPath], "codesign bundled huma CLI");
      runChecked(
        [codesign, "--force", "--deep", "--sign", "-", appBundlePath],
        "codesign Huma.app",
      );
    }
    runChecked(
      [codesign, "--verify", "--deep", "--strict", appBundlePath],
      "codesign --verify Huma.app",
    );

    // 6. Package .zip and .dmg installers (with explicit -size on hdiutil and optional notarization)
    const zipPath = join(outDir, `Huma-darwin-${options.arch}.zip`);
    rmSync(zipPath, { force: true });
    console.log(`[6/6] Packaging ${zipPath}...`);
    runChecked(
      [ditto, "-c", "-k", "--sequesterRsrc", "--keepParent", appBundlePath, zipPath],
      "ditto zip packaging",
    );

    let dmgPath: string | null = null;
    if (!options.noDmg && hdiutil) {
      dmgPath = join(outDir, `Huma-darwin-${options.arch}.dmg`);
      rmSync(dmgPath, { force: true });

      const dmgStagingDir = join(stagingRoot, "dmg-root");
      mkdirSync(dmgStagingDir, { recursive: true });
      const stagedApp = join(dmgStagingDir, "Huma.app");
      runChecked([ditto, appBundlePath, stagedApp], "ditto stage Huma.app for DMG");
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
    }

    // Optional Apple notarization & stapling when Developer ID + notary credentials are configured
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
        // Re-pack .zip so it includes the stapled notarization ticket inside Huma.app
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

    const zipSizeMb = (statSync(zipPath).size / (1024 * 1024)).toFixed(2);
    const dmgSummary = dmgPath
      ? `, DMG=${dmgPath} (${(statSync(dmgPath).size / (1024 * 1024)).toFixed(2)} MiB)`
      : "";
    console.log(
      `Built Huma.app v${options.version} (${options.arch}): bundle=${appBundlePath}, ZIP=${zipPath} (${zipSizeMb} MiB)${dmgSummary}`,
    );

    return {
      arch: options.arch,
      version: options.version,
      appBundlePath,
      zipPath,
      dmgPath,
    };
  } finally {
    rmSync(stagingRoot, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const arch = normalizeArch(parseArg(process.argv, "arch"));
  const version = normalizeVersion(parseArg(process.argv, "version"));
  const outDir = parseArg(process.argv, "out-dir") ?? join("dist", "macos-app");
  const cliBin = parseArg(process.argv, "cli-bin");
  const noDmg = hasFlag(process.argv, "no-dmg");

  buildMacOsApp({
    arch,
    version,
    outDir,
    cliBin,
    noDmg,
  });
}
