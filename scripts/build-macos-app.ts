import {
  chmodSync,
  copyFileSync,
  existsSync,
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

    // 5. Ad-hoc sign Huma.app and strictly verify signature
    console.log("[5/6] Ad-hoc signing and verifying Huma.app...");
    if (existsSync("/usr/bin/xattr")) {
      // Clear any Finder/quarantine xattrs that can break codesign
      Bun.spawnSync(["/usr/bin/xattr", "-cr", appBundlePath], {
        stdin: "ignore",
        stdout: "ignore",
        stderr: "ignore",
      });
    }
    runChecked([codesign, "--force", "--sign", "-", bundledCliPath], "codesign bundled huma CLI");
    runChecked(
      [codesign, "--force", "--deep", "--sign", "-", appBundlePath],
      "codesign Huma.app",
    );
    runChecked(
      [codesign, "--verify", "--deep", "--strict", appBundlePath],
      "codesign --verify Huma.app",
    );

    // 6. Package .zip and .dmg installers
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

      console.log(`      Packaging ${dmgPath}...`);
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
