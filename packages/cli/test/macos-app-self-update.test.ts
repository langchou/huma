import { createHash } from "node:crypto";
import { afterEach, describe, expect, test } from "bun:test";
import {
  chmodSync,
  copyFileSync,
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
import { readUpdateCheckCache } from "../src/update.ts";

const REPO_ROOT = resolve(import.meta.dir, "../../..");
const MACOS_APP_DIR = join(REPO_ROOT, "apps", "menubar-macos");
const MACOS_APP_PLIST = join(MACOS_APP_DIR, "Info.plist");
const MACOS_APP_PACKAGE_SWIFT = join(MACOS_APP_DIR, "Package.swift");
const MACOS_APP_SWIFT_SOURCES_DIR = join(MACOS_APP_DIR, "Sources", "HumaBar");
const MACOS_APP_SWIFT_MAIN = join(MACOS_APP_SWIFT_SOURCES_DIR, "main.swift");
const MACOS_APP_SWIFT_UPDATER = join(MACOS_APP_SWIFT_SOURCES_DIR, "AppUpdater.swift");
const MACOS_APP_SWIFT_WINDOW = join(MACOS_APP_SWIFT_SOURCES_DIR, "UpdateWindow.swift");
const BUILD_MACOS_APP_SCRIPT = join(REPO_ROOT, "scripts", "build-macos-app.ts");

const tempDirs: string[] = [];
const activeServers: Array<{ stop: (closeActiveConnections?: boolean) => void }> = [];

afterEach(() => {
  while (activeServers.length > 0) {
    const srv = activeServers.pop();
    try {
      srv?.stop(true);
    } catch {
      // ignore cleanup errors
    }
  }
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir && existsSync(dir)) {
      // Restore write permissions on any chmod'd test dirs before removing
      try {
        chmodSync(dir, 0o755);
      } catch {
        // ignore
      }
      rmSync(dir, { recursive: true, force: true });
    }
  }
});

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function resolveTool(name: string, preferred?: string): string | null {
  if (preferred && existsSync(preferred)) {
    return preferred;
  }
  return Bun.which(name);
}

function listSwiftSources(): string[] {
  return readdirSync(MACOS_APP_SWIFT_SOURCES_DIR)
    .filter((f) => f.endsWith(".swift"))
    .sort()
    .map((f) => join(MACOS_APP_SWIFT_SOURCES_DIR, f));
}

function targetZipAssetNameForHost(): string {
  return process.arch === "arm64" ? "Huma-darwin-arm64.zip" : "Huma-darwin-x64.zip";
}

function sha256File(filePath: string): string {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

function runChecked(cmd: string[], label: string): string {
  const res = Bun.spawnSync(cmd, { stdout: "pipe", stderr: "pipe" });
  if (res.exitCode !== 0) {
    throw new Error(
      `${label} failed (exit ${res.exitCode}):\nSTDOUT:\n${res.stdout.toString()}\nSTDERR:\n${res.stderr.toString()}`,
    );
  }
  return res.stdout.toString();
}

async function runAsync(
  cmd: string[],
  env: Record<string, string | undefined>,
): Promise<{ exitCode: number; stdout: string; stderr: string }> {
  const proc = Bun.spawn(cmd, {
    env,
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

function buildMockSignedAppBundle(options: {
  parentDir: string;
  executableSourcePath: string;
  version: string;
  bundleId?: string;
  cliVersionOutput?: string;
  tamperAfterSign?: boolean;
  omitBundledCli?: boolean;
}): { appPath: string; zipPath: string; sha256: string } {
  const bundleId = options.bundleId ?? "dev.huma.menubar";
  const cliVersion = options.cliVersionOutput ?? options.version;
  const appPath = join(options.parentDir, "Huma.app");
  const contentsDir = join(appPath, "Contents");
  const macOsDir = join(contentsDir, "MacOS");
  const resourcesBinDir = join(contentsDir, "Resources", "bin");

  rmSync(appPath, { recursive: true, force: true });
  mkdirSync(macOsDir, { recursive: true });
  mkdirSync(resourcesBinDir, { recursive: true });

  const exePath = join(macOsDir, "Huma");
  copyFileSync(options.executableSourcePath, exePath);
  chmodSync(exePath, 0o755);

  const cliPath = join(resourcesBinDir, "huma");
  if (!options.omitBundledCli) {
    writeFileSync(cliPath, `#!/bin/sh\necho "${cliVersion}"\n`, "utf-8");
    chmodSync(cliPath, 0o755);
  }

  const plistTemplate = readFileSync(MACOS_APP_PLIST, "utf-8")
    .replaceAll("__HUMA_VERSION__", options.version)
    .replaceAll("__HUMA_BUILD_VERSION__", options.version)
    .replace("<string>dev.huma.menubar</string>", `<string>${bundleId}</string>`);
  const plistPath = join(contentsDir, "Info.plist");
  writeFileSync(plistPath, plistTemplate, "utf-8");

  const codesign = resolveTool("codesign", "/usr/bin/codesign")!;
  const ditto = resolveTool("ditto", "/usr/bin/ditto")!;

  if (!options.omitBundledCli) {
    runChecked([codesign, "--force", "--sign", "-", cliPath], "codesign mock CLI");
  }
  runChecked([codesign, "--force", "--deep", "--sign", "-", appPath], "codesign mock Huma.app");
  runChecked([codesign, "--verify", "--deep", "--strict", appPath], "codesign verify mock Huma.app");

  if (options.tamperAfterSign && !options.omitBundledCli) {
    // Mutate executable after signing so `codesign --verify --deep --strict` fails
    writeFileSync(cliPath, `#!/bin/sh\necho "tampered"\n`, "utf-8");
    chmodSync(cliPath, 0o755);
  }

  const zipPath = join(options.parentDir, targetZipAssetNameForHost());
  rmSync(zipPath, { force: true });
  runChecked(
    [ditto, "-c", "-k", "--sequesterRsrc", "--keepParent", appPath, zipPath],
    "ditto zip mock Huma.app",
  );

  return {
    appPath,
    zipPath,
    sha256: sha256File(zipPath),
  };
}

async function waitForCondition(
  predicate: () => boolean,
  timeoutMs: number = 6_000,
  pollMs: number = 50,
): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (predicate()) {
      return true;
    }
    await Bun.sleep(pollMs);
  }
  return predicate();
}

describe("macOS Huma.app native in-app self-update", () => {
  test("ships AppUpdater.swift, UpdateWindow.swift, Package.swift, and hardened build-macos-app.ts with security invariants", () => {
    expect(existsSync(MACOS_APP_SWIFT_UPDATER)).toBe(true);
    expect(existsSync(MACOS_APP_SWIFT_WINDOW)).toBe(true);
    expect(existsSync(MACOS_APP_PACKAGE_SWIFT)).toBe(true);
    expect(existsSync(BUILD_MACOS_APP_SCRIPT)).toBe(true);

    const updaterSrc = readFileSync(MACOS_APP_SWIFT_UPDATER, "utf-8");
    expect(updaterSrc).toContain("import CryptoKit");
    expect(updaterSrc).toContain("willPerformHTTPRedirection");
    expect(updaterSrc).toContain("SHA256SUMS");
    expect(updaterSrc).toContain("checksums-macos-app.txt");
    expect(updaterSrc).toContain("latest.json");
    expect(updaterSrc).toContain("Huma-darwin-arm64.zip");
    expect(updaterSrc).toContain("Huma-darwin-x64.zip");
    expect(updaterSrc).toContain("sysctl.proc_translated");
    expect(updaterSrc).toContain("SHA256()");
    expect(updaterSrc).toContain("/usr/bin/ditto");
    expect(updaterSrc).toContain("/usr/bin/codesign");
    expect(updaterSrc).toContain("com.apple.quarantine");
    expect(updaterSrc).toContain("lsregister");
    expect(updaterSrc).toContain("HUMA_RELEASES_API_URL");
    expect(updaterSrc).toContain("HUMA_RELEASES_DOWNLOAD_BASE");
    expect(updaterSrc).toContain("HUMA_GITHUB_TOKEN");
    expect(updaterSrc).toContain('PID="$1"');
    expect(updaterSrc).toContain('TARGET="${2%/}"');
    expect(updaterSrc).toContain('STAGED="${3%/}"');
    expect(updaterSrc).toContain('STAGING_ROOT="${4%/}"');
    expect(updaterSrc).toContain("POSIX_SPAWN_SETSID");
    expect(updaterSrc).toContain("POSIX_SPAWN_CLOEXEC_DEFAULT");
    expect(updaterSrc).toContain("posix_spawn(");
    expect(updaterSrc).toContain("READY");
    expect(updaterSrc).toContain("retired-$$");
    expect(updaterSrc).toContain("/usr/bin/open -n");
    expect(updaterSrc).toContain('exec "$EXEC_BIN"');
    expect(updaterSrc).toContain("mv -- ");
    expect(updaterSrc).toContain("rm -rf -- ");
    expect(updaterSrc).toContain('[ -e "$BACKUP" ] || [ -L "$BACKUP" ]');
    expect(updaterSrc).toContain("CFBundleExecutable");

    const windowSrc = readFileSync(MACOS_APP_SWIFT_WINDOW, "utf-8");
    expect(windowSrc).toContain("UpdateWindowController");
    expect(windowSrc).toContain("UpdateWindowState");
    expect(windowSrc).toContain("formatMarkdownReleaseNotes");
    expect(windowSrc).toContain("NSProgressIndicator");
    expect(windowSrc).toContain("NSApp.activate(ignoringOtherApps: true)");
    expect(windowSrc).toContain("handleSnoozeClick");
    expect(windowSrc).toContain("handleSkipVersionClick");
    expect(windowSrc).toContain("handleInstallOnQuitClick");

    const mainSrc = readFileSync(MACOS_APP_SWIFT_MAIN, "utf-8");
    expect(mainSrc).toContain("huma.justUpdatedToVersion");
    expect(mainSrc).toContain("migrateLegacyLaunchAgentPlistIfNeeded");
    expect(mainSrc).toContain("cleanupRetiredBundles");
    expect(mainSrc).toContain("shouldDisplayPostUpdateBanner");
    expect(mainSrc).toContain("if interactive && isShowingUpdateAlert");
    expect(mainSrc).toContain("loginItem.isEnabled = !isUpdateBusy");
    expect(mainSrc).toContain("needsMenuRebuildOnClose");
    expect(mainSrc).toContain("restartDaemonBestEffort");
    expect(mainSrc).toContain("--self-update-check");
    expect(mainSrc).toContain("--self-update-stage-and-swap");
    expect(mainSrc).toContain("--self-update-cleanup-retired");
    expect(mainSrc).toContain("立即重启并更新");
    expect(mainSrc).toContain("Restart to Update");
    expect(mainSrc).toContain("3 天后提醒");
    expect(mainSrc).toContain("Remind in 3 Days");
    expect(mainSrc).toContain("跳过此版本");
    expect(mainSrc).toContain("Skip Version");
    expect(mainSrc).toContain("稍后（退出时自动安装）");
    expect(mainSrc).toContain("Later (Install on Quit)");
    expect(mainSrc).toContain("正在校验 SHA-256…");
    expect(mainSrc).toContain("Verifying SHA-256…");
    expect(mainSrc).toContain("menuVersionFooter");

    const buildSrc = readFileSync(BUILD_MACOS_APP_SCRIPT, "utf-8");
    expect(buildSrc).toContain("collectSwiftSourceFiles");
    expect(buildSrc).toContain("computeExplicitDmgSizeMb");
    expect(buildSrc).toContain("MACOS_SIGN_IDENTITY");
    expect(buildSrc).toContain("notarytool");
    expect(buildSrc).toContain("stapler");

    const pkgSwift = readFileSync(MACOS_APP_PACKAGE_SWIFT, "utf-8");
    expect(pkgSwift).toContain('path: "Sources/HumaBar"');
  });

  test("verifies AppUpdater unit security/SemVer/localization/redirect rules via Swift 6 harness (macOS)", () => {
    if (process.platform !== "darwin") {
      return;
    }
    const swiftc = resolveTool("swiftc", "/usr/bin/swiftc");
    if (!swiftc) {
      return;
    }

    const swiftSources = listSwiftSources();
    for (const swiftVersion of ["5", "6"]) {
      runChecked(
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
        `swiftc -swift-version ${swiftVersion} -typecheck`,
      );
    }

    // Build a standalone unit harness combining main.swift's non-entrypoint declarations + AppUpdater.swift
    const mainSrc = readFileSync(MACOS_APP_SWIFT_MAIN, "utf-8");
    const entrypointIdx = mainSrc.indexOf("// MARK: - Headless Self-Update CLI Mode");
    expect(entrypointIdx).toBeGreaterThan(0);
    const mainLibSlice = mainSrc.slice(0, entrypointIdx);

    const harnessDir = createTempDir("huma-updater-unit-");
    const libPath = join(harnessDir, "HumaBarLib.swift");
    const harnessMainPath = join(harnessDir, "main.swift");
    const harnessBin = join(harnessDir, "updater-unit-tests");
    writeFileSync(libPath, mainLibSlice, "utf-8");
    writeFileSync(
      harnessMainPath,
      `import Foundation
import Darwin

func assertTrue(_ cond: Bool, _ label: String) {
    if !cond {
        fputs("FAIL: \\(label)\\n", stderr)
        exit(1)
    }
}

func assertEq<T: Equatable>(_ actual: T, _ expected: T, _ label: String) {
    if actual != expected {
        fputs("FAIL \\(label): expected \\(expected), got \\(actual)\\n", stderr)
        exit(1)
    }
}

// 1. SemVer 2.0.0 normal & prerelease precedence
assertTrue(isVersionNewer("0.2.7", than: "0.2.6"), "patch bump")
assertTrue(isVersionNewer("1.0.0", than: "1.0.0-rc.1"), "stable > prerelease")
assertTrue(!isVersionNewer("1.0.0-rc.1", than: "1.0.0"), "prerelease < stable")
assertTrue(isVersionNewer("1.0.0-alpha.10", than: "1.0.0-alpha.2"), "numeric prerelease precedence")
assertTrue(isVersionNewer("1.0.0-beta", than: "1.0.0-alpha.99"), "lexicographic prerelease precedence")
assertTrue(!isVersionNewer("1.0.0+build.2", than: "1.0.0+build.1"), "build metadata ignored")
assertEq(normalizeSemver("v1.2.3-rc.1"), "1.2.3-rc.1", "normalize strips v")

// 2. Strict URL validation
assertTrue((try? AppUpdater.validateUpdaterUrl("https://api.github.com/repos/langchou/huma/releases/latest", label: "api")) != nil, "https allowed")
assertTrue((try? AppUpdater.validateUpdaterUrl("http://127.0.0.1:8080/test", label: "loopback")) != nil, "127.0.0.1 http allowed")
assertTrue((try? AppUpdater.validateUpdaterUrl("http://localhost:8080/test", label: "loopback")) != nil, "localhost http allowed")
assertTrue((try? AppUpdater.validateUpdaterUrl("http://[::1]:8080/test", label: "loopback")) != nil, "::1 http allowed")
assertTrue((try? AppUpdater.validateUpdaterUrl("http://example.com/update.zip", label: "remote")) == nil, "non-loopback http rejected")
assertTrue((try? AppUpdater.validateUpdaterUrl("http://127.0.0.1.evil.com/update.zip", label: "spoof")) == nil, "spoofed loopback rejected")
assertTrue((try? AppUpdater.validateUpdaterUrl("file:///etc/passwd", label: "file")) == nil, "file scheme rejected")

// 3. Redirect security: protocol downgrade, max 5 redirects, cross-origin Authorization stripping
let httpsOrigin = URL(string: "https://api.github.com/repos/langchou/huma/releases/latest")!
var downgradeReq = URLRequest(url: URL(string: "http://127.0.0.1:8080/downgraded")!)
let downgradeDecision = AppUpdater.evaluateRedirect(currentUrl: httpsOrigin, proposedRequest: downgradeReq, redirectCount: 0)
if case .reject(.protocolDowngrade) = downgradeDecision {
    // expected
} else {
    assertTrue(false, "HTTPS -> HTTP downgrade must be rejected (got \\(downgradeDecision))")
}

let okSameOriginUrl = URL(string: "https://api.github.com/other/path")!
var sameOriginReq = URLRequest(url: okSameOriginUrl)
sameOriginReq.setValue("Bearer secret123", forHTTPHeaderField: "Authorization")
let tooManyDecision = AppUpdater.evaluateRedirect(currentUrl: httpsOrigin, proposedRequest: sameOriginReq, redirectCount: 5)
if case .reject(.tooManyRedirects) = tooManyDecision {
    // expected
} else {
    assertTrue(false, "redirectCount >= 5 must be rejected")
}

let sameOriginDecision = AppUpdater.evaluateRedirect(currentUrl: httpsOrigin, proposedRequest: sameOriginReq, redirectCount: 1)
if case .allow(let req) = sameOriginDecision {
    assertEq(req.value(forHTTPHeaderField: "Authorization"), "Bearer secret123", "same-origin keeps Authorization")
} else {
    assertTrue(false, "same-origin redirect should be allowed")
}

var crossOriginReq = URLRequest(url: URL(string: "https://objects.githubusercontent.com/release/Huma.zip")!)
crossOriginReq.setValue("Bearer secret123", forHTTPHeaderField: "Authorization")
crossOriginReq.setValue("Huma.app/0.2.6", forHTTPHeaderField: "User-Agent")
let crossOriginDecision = AppUpdater.evaluateRedirect(currentUrl: httpsOrigin, proposedRequest: crossOriginReq, redirectCount: 1)
if case .allow(let req) = crossOriginDecision {
    assertTrue(req.value(forHTTPHeaderField: "Authorization") == nil, "cross-origin strips Authorization")
    assertEq(req.value(forHTTPHeaderField: "User-Agent"), "Huma.app/0.2.6", "cross-origin keeps User-Agent")
} else {
    assertTrue(false, "cross-origin https redirect should be allowed")
}

// 4. Localized release notes extraction
let bilingualBody = """
<!-- lang:en -->
### What's New
- **One-click update**: Native URLSession updater.
<!-- /lang:en -->

---

<!-- lang:zh-CN -->
### 更新内容
- **一键更新**：内置原生 URLSession 更新器。
<!-- /lang:zh-CN -->
"""
let enNotes = AppUpdater.extractLocalizedReleaseNotes(bilingualBody, locale: .en)
let zhNotes = AppUpdater.extractLocalizedReleaseNotes(bilingualBody, locale: .zhCN)
assertTrue(enNotes.contains("One-click update") && !enNotes.contains("一键更新"), "en notes isolated")
assertTrue(zhNotes.contains("一键更新") && !zhNotes.contains("One-click update"), "zh-CN notes isolated")
let monoBody = "Bug fixes and stability improvements."
assertEq(AppUpdater.extractLocalizedReleaseNotes(monoBody, locale: .zhCN), monoBody, "monolingual fallback")

// 5. Checksums parsing
let validHash = String(repeating: "a", count: 64)
let parsedSums = AppUpdater.parseChecksumsFile("""
# macOS release checksums
\\(validHash)  Huma-darwin-arm64.zip
not-a-valid-line
\\(String(repeating: "B", count: 64)) *./Huma-darwin-x64.zip
""")
assertEq(parsedSums["Huma-darwin-arm64.zip"], validHash, "arm64 checksum parsed")
assertEq(parsedSums["Huma-darwin-x64.zip"], String(repeating: "b", count: 64), "x64 checksum normalized lowercase")

// 6. Bundle location guard
let tmpRoot = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("huma-loc-guard-\\(UUID().uuidString)")
try FileManager.default.createDirectory(at: tmpRoot, withIntermediateDirectories: true)
defer {
    _ = chmod(tmpRoot.appendingPathComponent("ro-dir").path, 0o755)
    try? FileManager.default.removeItem(at: tmpRoot)
}

let nonAppDir = tmpRoot.appendingPathComponent("NotAnApp")
try FileManager.default.createDirectory(at: nonAppDir, withIntermediateDirectories: true)
if case .failure(.notUpdatableInPlace(.notAppBundle)) = AppUpdater.validateTargetBundleUpdatable(nonAppDir) {
    // ok
} else {
    assertTrue(false, "non-.app must be rejected")
}

let dmgMountedApp = URL(fileURLWithPath: "/Volumes/Huma/Huma.app")
if case .failure(.notUpdatableInPlace(.mountedVolume)) = AppUpdater.validateTargetBundleUpdatable(dmgMountedApp) {
    // ok
} else {
    assertTrue(false, "/Volumes/ mounted DMG app must be rejected")
}

let translocatedApp = URL(fileURLWithPath: "/private/var/folders/xx/AppTranslocation/ABC/d/Huma.app")
if case .failure(.notUpdatableInPlace(.appTranslocated)) = AppUpdater.validateTargetBundleUpdatable(translocatedApp) {
    // ok
} else {
    assertTrue(false, "AppTranslocation path must be rejected")
}

let goodApp = tmpRoot.appendingPathComponent("Huma.app")
try FileManager.default.createDirectory(at: goodApp, withIntermediateDirectories: true)
if case .success = AppUpdater.validateTargetBundleUpdatable(goodApp) {
    // ok
} else {
    assertTrue(false, "writable .app must be accepted")
}

let symApp = tmpRoot.appendingPathComponent("SymHuma.app")
try FileManager.default.createSymbolicLink(atPath: symApp.path, withDestinationPath: goodApp.path)
if case .failure(.notUpdatableInPlace(.symlinkTarget)) = AppUpdater.validateTargetBundleUpdatable(symApp) {
    // ok
} else {
    assertTrue(false, "symlinked .app must be rejected")
}

let roDir = tmpRoot.appendingPathComponent("ro-dir")
let roApp = roDir.appendingPathComponent("Huma.app")
try FileManager.default.createDirectory(at: roApp, withIntermediateDirectories: true)
chmod(roDir.path, 0o555)
if case .failure(.notUpdatableInPlace(.notWritable)) = AppUpdater.validateTargetBundleUpdatable(roApp) {
    // ok
} else {
    assertTrue(false, "read-only parent dir must be rejected")
}

// 7. P0 #1: posix_spawn swap helper detaches into its own session & PGID (survives legacy LaunchAgent exit)
let detachRoot = tmpRoot.appendingPathComponent("detach-check")
try FileManager.default.createDirectory(at: detachRoot, withIntermediateDirectories: true)
let fakeTarget = detachRoot.appendingPathComponent("Target.app")
let fakeStaged = detachRoot.appendingPathComponent("Staged.app")
try FileManager.default.createDirectory(at: fakeTarget, withIntermediateDirectories: true)
try FileManager.default.createDirectory(at: fakeStaged, withIntermediateDirectories: true)
// Pass current process PID so helper stays waiting in its loop while we inspect PGID/SID
let helperPid = try AppUpdater.spawnAtomicSwapHelper(
    currentPid: ProcessInfo.processInfo.processIdentifier,
    targetAppPath: fakeTarget.path,
    stagedAppPath: fakeStaged.path,
    stagingRootPath: detachRoot.path,
    relaunch: false
)
defer {
    _ = kill(-helperPid, SIGKILL)
    _ = kill(helperPid, SIGKILL)
    var status: Int32 = 0
    _ = waitpid(helperPid, &status, 0)
}
let parentPgid = getpgid(0)
let parentSid = getsid(0)
let helperPgid = getpgid(helperPid)
let helperSid = getsid(helperPid)
assertTrue(helperPid > 0, "helper pid positive")
assertEq(helperPgid, helperPid, "helper must be leader of its own PGID")
assertTrue(helperPgid != parentPgid, "helper PGID must differ from parent PGID")
assertEq(helperSid, helperPid, "helper must be leader of its own session (POSIX_SPAWN_SETSID)")
assertTrue(helperSid != parentSid, "helper SID must differ from parent SID")

// 8. P0 #1b: Legacy LaunchAgent plist migration adds AbandonProcessGroup=true atomically and refuses symlinks
let legacyPlistPath = tmpRoot.appendingPathComponent("dev.huma.menubar.plist").path
let legacyXml = """
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>dev.huma.menubar</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Applications/Huma.app/Contents/MacOS/Huma</string>
  </array>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
</dict>
</plist>
"""
try legacyXml.write(toFile: legacyPlistPath, atomically: true, encoding: .utf8)
assertTrue(migrateLegacyLaunchAgentPlistIfNeeded(plistPath: legacyPlistPath), "legacy plist should migrate")
let migratedXml = try String(contentsOfFile: legacyPlistPath, encoding: .utf8)
assertTrue(migratedXml.contains("<key>AbandonProcessGroup</key>"), "migrated plist has AbandonProcessGroup key")
assertTrue(migratedXml.contains("/Applications/Huma.app/Contents/MacOS/Huma"), "migrated plist preserves ProgramArguments")
assertTrue(!migrateLegacyLaunchAgentPlistIfNeeded(plistPath: legacyPlistPath), "migration must be idempotent")
let symPlistPath = tmpRoot.appendingPathComponent("sym.plist").path
try FileManager.default.createSymbolicLink(atPath: symPlistPath, withDestinationPath: legacyPlistPath)
assertTrue(!migrateLegacyLaunchAgentPlistIfNeeded(plistPath: symPlistPath), "symlinked plist refused")

// 9. P0 #2: validateStagedAppBundle enforces Contents/Resources, bin, huma real files & CFBundleExecutable == Huma
func makeTestStagedBundle(name: String, bundleExec: String = "Huma", includeCli: Bool = true, symlinkResources: Bool = false, symlinkCli: Bool = false) throws -> String {
    let app = tmpRoot.appendingPathComponent(name)
    let contents = app.appendingPathComponent("Contents")
    let macos = contents.appendingPathComponent("MacOS")
    try FileManager.default.createDirectory(at: macos, withIntermediateDirectories: true)
    let exe = macos.appendingPathComponent("Huma")
    try Data("#!/bin/sh\\nexit 0\\n".utf8).write(to: exe)
    try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: exe.path)
    let plistXml = """
    <?xml version="1.0" encoding="UTF-8"?>
    <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
    <plist version="1.0"><dict>
      <key>CFBundleIdentifier</key><string>dev.huma.menubar</string>
      <key>CFBundleExecutable</key><string>\\(bundleExec)</string>
      <key>CFBundleShortVersionString</key><string>9.9.9</string>
    </dict></plist>
    """
    try plistXml.write(to: contents.appendingPathComponent("Info.plist"), atomically: true, encoding: .utf8)
    let outsideBin = tmpRoot.appendingPathComponent("outside-\\(name)")
    try FileManager.default.createDirectory(at: outsideBin.appendingPathComponent("bin"), withIntermediateDirectories: true)
    let outsideCli = outsideBin.appendingPathComponent("bin/huma")
    try Data("#!/bin/sh\\necho 9.9.9\\n".utf8).write(to: outsideCli)
    try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: outsideCli.path)

    let resources = contents.appendingPathComponent("Resources")
    if symlinkResources {
        try FileManager.default.createSymbolicLink(atPath: resources.path, withDestinationPath: outsideBin.path)
    } else {
        let binDir = resources.appendingPathComponent("bin")
        try FileManager.default.createDirectory(at: binDir, withIntermediateDirectories: true)
        let cli = binDir.appendingPathComponent("huma")
        if symlinkCli {
            try FileManager.default.createSymbolicLink(atPath: cli.path, withDestinationPath: outsideCli.path)
        } else if includeCli {
            try Data("#!/bin/sh\\necho 9.9.9\\n".utf8).write(to: cli)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: cli.path)
        }
    }
    return app.path
}

let okStaged = try makeTestStagedBundle(name: "OkStaged.app")
try AppUpdater.validateStagedAppBundle(at: okStaged, expectedVersion: "9.9.9", verifyCodesign: false)

let missingCliStaged = try makeTestStagedBundle(name: "NoCli.app", includeCli: false)
do {
    try AppUpdater.validateStagedAppBundle(at: missingCliStaged, expectedVersion: "9.9.9", verifyCodesign: false)
    assertTrue(false, "missing bundled CLI must be rejected")
} catch AppUpdateError.invalidStagedBundle {
    // ok
}

let symResStaged = try makeTestStagedBundle(name: "SymRes.app", symlinkResources: true)
do {
    try AppUpdater.validateStagedAppBundle(at: symResStaged, expectedVersion: "9.9.9", verifyCodesign: false)
    assertTrue(false, "symlinked Contents/Resources must be rejected")
} catch AppUpdateError.invalidStagedBundle {
    // ok
}

let symCliStaged = try makeTestStagedBundle(name: "SymCli.app", symlinkCli: true)
do {
    try AppUpdater.validateStagedAppBundle(at: symCliStaged, expectedVersion: "9.9.9", verifyCodesign: false)
    assertTrue(false, "symlinked Contents/Resources/bin/huma must be rejected")
} catch AppUpdateError.invalidStagedBundle {
    // ok
}

let badExecStaged = try makeTestStagedBundle(name: "BadExec.app", bundleExec: "EvilBinary")
do {
    try AppUpdater.validateStagedAppBundle(at: badExecStaged, expectedVersion: "9.9.9", verifyCodesign: false)
    assertTrue(false, "mismatched CFBundleExecutable must be rejected")
} catch AppUpdateError.invalidStagedBundle {
    // ok
}

// 10. P1 #4: API tag path traversal & version/downgrade guard
let dummyConfig = AppConfig(
    humaHome: tmpRoot.path,
    explicitHumaBin: nil,
    humaScript: nil,
    harnessHome: nil,
    currentVersion: "0.2.6",
    bundledCliPath: nil,
    appExecutablePath: "/Applications/Huma.app/Contents/MacOS/Huma",
    noAutoDaemon: true,
    noAutoUpdateCheck: true
)
let dummyUpdater = AppUpdater(
    config: dummyConfig,
    updaterEnv: AppUpdaterEnvironment(
        repo: "langchou/huma",
        apiBase: "http://127.0.0.1:1",
        downloadBase: nil,
        humaGithubToken: nil,
        githubToken: nil
    )
)
do {
    _ = try dummyUpdater.fetchRelease(tag: "../../../attacker/repo/releases/latest")
    assertTrue(false, "traversal tag must be rejected before network")
} catch AppUpdateError.invalidMetadata {
    // ok
}

let sampleRelease027 = AppUpdateReleaseInfo(
    tagName: "v0.2.7", version: "0.2.7", name: "v0.2.7", body: "",
    publishedAt: nil, htmlUrl: "https://github.com/langchou/huma/releases/tag/v0.2.7",
    prerelease: false, assets: []
)
try AppUpdater.validateReleaseUpgradeTarget(resolved: sampleRelease027, expectedVersion: "0.2.7", currentVersion: "0.2.6")
do {
    try AppUpdater.validateReleaseUpgradeTarget(resolved: sampleRelease027, expectedVersion: "0.2.8", currentVersion: "0.2.6")
    assertTrue(false, "version mismatch must be rejected")
} catch AppUpdateError.invalidMetadata {
    // ok
}
let sampleRelease025 = AppUpdateReleaseInfo(
    tagName: "v0.2.5", version: "0.2.5", name: "v0.2.5", body: "",
    publishedAt: nil, htmlUrl: "https://github.com/langchou/huma/releases/tag/v0.2.5",
    prerelease: false, assets: []
)
do {
    try AppUpdater.validateReleaseUpgradeTarget(resolved: sampleRelease025, expectedVersion: "0.2.5", currentVersion: "0.2.6")
    assertTrue(false, "downgrade must be rejected")
} catch AppUpdateError.invalidMetadata {
    // ok
}

// 11. P1 #5: Rollback false banner suppression
assertTrue(shouldDisplayPostUpdateBanner(justUpdatedToVersion: "9.9.9", currentVersion: "0.2.6") == nil, "rollback suppresses false banner")
assertEq(shouldDisplayPostUpdateBanner(justUpdatedToVersion: "v9.9.9", currentVersion: "9.9.9"), "9.9.9", "matching version displays banner")
assertTrue(shouldDisplayPostUpdateBanner(justUpdatedToVersion: "invalid", currentVersion: "0.2.6") == nil, "invalid marker suppressed")

// 12. Rosetta auto-heal asset resolution
assertEq(AppUpdater.resolveTargetZipAssetName(isArm64Build: true, isTranslatedUnderRosetta: false), "Huma-darwin-arm64.zip", "native arm64")
assertEq(AppUpdater.resolveTargetZipAssetName(isArm64Build: false, isTranslatedUnderRosetta: true), "Huma-darwin-arm64.zip", "x64 under Rosetta heals to arm64")
assertEq(AppUpdater.resolveTargetZipAssetName(isArm64Build: false, isTranslatedUnderRosetta: false), "Huma-darwin-x64.zip", "native x64")

// 13. latest.json static manifest parsing + SHA256SUMS wiring
let sampleSha = String(repeating: "c", count: 64)
let manifestJson = """
{
  "schemaVersion": 1,
  "version": "0.2.7",
  "tag": "v0.2.7",
  "name": "Huma v0.2.7",
  "publishedAt": "2026-12-02T10:00:00Z",
  "releaseUrl": "https://github.com/langchou/huma/releases/tag/v0.2.7",
  "notesByLocale": {
    "en": "### What's New\\\\n- Static manifest support",
    "zh-CN": "### 更新内容\\\\n- 支持静态清单"
  },
  "checksumsFile": "SHA256SUMS",
  "assets": {
    "Huma-darwin-arm64.zip": {
      "url": "https://github.com/langchou/huma/releases/download/v0.2.7/Huma-darwin-arm64.zip",
      "size": 24000000,
      "sha256": "\\(sampleSha)"
    }
  }
}
"""
let parsedManifest = try AppUpdater.parseLatestManifestData(
    Data(manifestJson.utf8),
    repo: "langchou/huma",
    manifestSourceUrl: URL(string: "https://github.com/langchou/huma/releases/latest/download/latest.json")!
)
assertEq(parsedManifest.version, "0.2.7", "manifest version")
assertEq(parsedManifest.tagName, "v0.2.7", "manifest tag")
assertEq(parsedManifest.prerelease, false, "stable manifest prerelease == false")
assertEq(parsedManifest.checksumsFile, "SHA256SUMS", "manifest checksumsFile preserved")
assertEq(parsedManifest.manifestAssetSha256["Huma-darwin-arm64.zip"], sampleSha, "manifest sha256 recorded")
assertTrue(parsedManifest.assets.contains { $0.name == "SHA256SUMS" && $0.browserDownloadUrl.hasSuffix("/SHA256SUMS") }, "SHA256SUMS asset wired")
assertTrue(AppUpdater.extractLocalizedReleaseNotes(parsedManifest.body, locale: .zhCN).contains("支持静态清单"), "manifest zh-CN notes")
assertTrue(AppUpdater.extractLocalizedReleaseNotes(parsedManifest.body, locale: .en).contains("Static manifest support"), "manifest en notes")

// 13b. P0 #1 + P1 #6: parseLatestManifestData rejects untrusted asset hosts, unsupported schemaVersion, tag/version mismatch, and derives prerelease
let evilHostManifest = """
{
  "schemaVersion": 1,
  "version": "0.2.7",
  "tag": "v0.2.7",
  "assets": {
    "Huma-darwin-arm64.zip": {
      "url": "https://evil.example.com/Huma-darwin-arm64.zip",
      "size": 100
    }
  }
}
"""
do {
    _ = try AppUpdater.parseLatestManifestData(
        Data(evilHostManifest.utf8),
        repo: "langchou/huma",
        manifestSourceUrl: URL(string: "https://github.com/langchou/huma/releases/latest/download/latest.json")!
    )
    assertTrue(false, "untrusted manifest asset host must be rejected")
} catch let err as AppUpdateError {
    if case .insecureUrl = err {} else { assertTrue(false, "expected insecureUrl for untrusted manifest asset host, got \\(err)") }
}

let badSchemaManifest = #"{"schemaVersion":2,"version":"0.2.7","tag":"v0.2.7","assets":{}}"#
do {
    _ = try AppUpdater.parseLatestManifestData(
        Data(badSchemaManifest.utf8),
        repo: "langchou/huma",
        manifestSourceUrl: URL(string: "https://github.com/langchou/huma/releases/latest/download/latest.json")!
    )
    assertTrue(false, "schemaVersion 2 must be rejected")
} catch let err as AppUpdateError {
    if case .invalidMetadata = err {} else { assertTrue(false, "expected invalidMetadata for schemaVersion 2, got \\(err)") }
}

let mismatchManifest = #"{"schemaVersion":1,"version":"0.2.7","tag":"v0.9.9","assets":{}}"#
do {
    _ = try AppUpdater.parseLatestManifestData(
        Data(mismatchManifest.utf8),
        repo: "langchou/huma",
        manifestSourceUrl: URL(string: "https://github.com/langchou/huma/releases/latest/download/latest.json")!
    )
    assertTrue(false, "mismatched tag/version must be rejected")
} catch let err as AppUpdateError {
    if case .invalidMetadata = err {} else { assertTrue(false, "expected invalidMetadata for tag/version mismatch, got \\(err)") }
}

let prereleaseManifest = #"{"schemaVersion":1,"version":"0.2.8-rc.1","tag":"v0.2.8-rc.1","checksumsFile":"CUSTOM_SUMS","assets":{"Huma-darwin-arm64.zip":{"url":"https://release-assets.githubusercontent.com/langchou/huma/Huma-darwin-arm64.zip","size":100}}}"#
let parsedPrerelease = try AppUpdater.parseLatestManifestData(
    Data(prereleaseManifest.utf8),
    repo: "langchou/huma",
    manifestSourceUrl: URL(string: "https://github.com/langchou/huma/releases/latest/download/latest.json")!
)
assertEq(parsedPrerelease.prerelease, true, "prerelease derived from semver")
assertEq(parsedPrerelease.checksumsFile, "CUSTOM_SUMS", "custom checksumsFile stored")

// 13c. P0 #3: Strict Content-Range validation
let validCr = AppUpdater.parseContentRange("bytes 10-19/100")
assertEq(validCr?.start, 10, "valid CR start")
assertEq(validCr?.end, 19, "valid CR end")
assertEq(validCr?.total, 100, "valid CR total")
let openCr = AppUpdater.parseContentRange("bytes 10-19/*")
assertEq(openCr?.start, 10, "open CR start")
assertTrue(openCr?.total == nil, "open CR total nil")
assertTrue(AppUpdater.parseContentRange("bytes 20-10/100") == nil, "CR end < start rejected")
assertTrue(AppUpdater.parseContentRange("bytes 10-19/15") == nil, "CR total <= end rejected")
assertTrue(AppUpdater.parseContentRange("bytes 10-19/abc") == nil, "CR non-numeric total rejected")
assertTrue(AppUpdater.parseContentRange("bytes -1-10/100") == nil, "CR negative start rejected")

// 13d. P2 #3: HUMA_RELEASES_MANIFEST_URL preferred over HUMA_LATEST_MANIFEST_URL
let envBoth = AppUpdaterEnvironment.fromProcessEnvironment([
    "HUMA_RELEASES_MANIFEST_URL": "https://github.com/langchou/huma/releases/download/v0.2.7/latest.json",
    "HUMA_LATEST_MANIFEST_URL": "https://github.com/langchou/huma/releases/download/v0.2.6/latest.json",
])
assertEq(envBoth.latestManifestUrl, "https://github.com/langchou/huma/releases/download/v0.2.7/latest.json", "HUMA_RELEASES_MANIFEST_URL preferred")
let envLegacy = AppUpdaterEnvironment.fromProcessEnvironment([
    "HUMA_LATEST_MANIFEST_URL": "https://github.com/langchou/huma/releases/download/v0.2.6/latest.json",
])
assertEq(envLegacy.latestManifestUrl, "https://github.com/langchou/huma/releases/download/v0.2.6/latest.json", "HUMA_LATEST_MANIFEST_URL fallback")

// 14. Mirror validation & prefix rewriting (P1 #3 smuggling & targetUrl credentials checks)
assertTrue(AppUpdater.validateMirrorUrl("http://evil.example.com") == nil, "non-https mirror rejected")
assertTrue(AppUpdater.validateMirrorUrl("https://user:pass@mirror.example.com") == nil, "credentialed mirror rejected")
assertTrue(AppUpdater.validateMirrorUrl("https://mirror.example.com/p?") == nil, "bare query mirror rejected")
assertTrue(AppUpdater.validateMirrorUrl("https://mirror.example.com/p#") == nil, "bare fragment mirror rejected")
assertTrue(AppUpdater.validateMirrorUrl("https://mirror.example.com/with space") == nil, "space in mirror rejected")
assertEq(AppUpdater.validateMirrorUrl("https://mirror.example.com/"), "https://mirror.example.com", "https mirror normalized")
assertEq(
    AppUpdater.applyMirrorPrefix(to: "https://github.com/langchou/huma/releases/download/v0.2.7/Huma-darwin-arm64.zip", mirror: "https://mirror.example.com")?.absoluteString,
    "https://mirror.example.com/https://github.com/langchou/huma/releases/download/v0.2.7/Huma-darwin-arm64.zip",
    "mirror prefix rewrites github.com URL"
)
assertTrue(
    AppUpdater.applyMirrorPrefix(to: "https://user:pass@github.com/langchou/huma/releases/download/v0.2.7/Huma-darwin-arm64.zip", mirror: "https://mirror.example.com") == nil,
    "mirror prefix rejects credentialed targetUrl"
)
assertTrue(
    AppUpdater.applyMirrorPrefix(to: "http://github.com/langchou/huma/releases/download/v0.2.7/Huma-darwin-arm64.zip", mirror: "https://mirror.example.com") == nil,
    "mirror prefix rejects non-https github targetUrl"
)

// 15. Preferences persistence (preserves unrelated config.json keys) + 3-day snooze + version skip
let testSuiteName = "dev.huma.test.prefs.\\(UUID().uuidString)"
let testDefaults = UserDefaults(suiteName: testSuiteName)!
defer { testDefaults.removePersistentDomain(forName: testSuiteName) }

let testCfgPath = tmpRoot.appendingPathComponent("config.json").path
let initialCfg = """
{
  "deviceId": "dev-123",
  "language": "zh-CN",
  "update": {
    "proxy": "http://127.0.0.1:7890"
  }
}
"""
try initialCfg.write(toFile: testCfgPath, atomically: true, encoding: .utf8)
var loadedPrefs = UpdatePreferencesStore.load(configPath: testCfgPath, defaults: testDefaults)
assertEq(loadedPrefs.proxy, "http://127.0.0.1:7890", "reads existing update.proxy")
loadedPrefs.checkIntervalHours = 24
loadedPrefs.autoDownload = false
loadedPrefs.mirror = "https://mirror.example.com"
loadedPrefs.snoozeForThreeDays()
assertTrue(loadedPrefs.isSnoozed(), "snoozed for 3 days")
assertTrue(!loadedPrefs.shouldAutoDownloadOrNotify(version: "0.2.7"), "snooze blocks auto download")
loadedPrefs.skipVersion("v0.2.7")
assertTrue(loadedPrefs.isVersionSkipped("0.2.7"), "version skipped")
UpdatePreferencesStore.save(loadedPrefs, configPath: testCfgPath, defaults: testDefaults)

let rawAfterSave = try Data(contentsOf: URL(fileURLWithPath: testCfgPath))
let jsonAfterSave = try JSONSerialization.jsonObject(with: rawAfterSave) as! [String: Any]
assertEq(jsonAfterSave["deviceId"] as? String, "dev-123", "unrelated deviceId preserved")
assertEq(jsonAfterSave["language"] as? String, "zh-CN", "unrelated language preserved")
let reloadedPrefs = UpdatePreferencesStore.load(configPath: testCfgPath, defaults: testDefaults)
assertEq(reloadedPrefs.checkIntervalHours, 24, "interval persisted")
assertEq(reloadedPrefs.autoDownload, false, "autoDownload persisted")
assertEq(reloadedPrefs.mirror, "https://mirror.example.com", "mirror persisted")
assertEq(reloadedPrefs.proxy, "http://127.0.0.1:7890", "update.proxy preserved on save")
assertTrue(reloadedPrefs.isVersionSkipped("0.2.7"), "skippedVersion persisted")
assertTrue(!reloadedPrefs.isVersionSkipped("0.2.8"), "newer version not skipped")

// 16. Retired bundle cleanup (removes retired-* safely without following symlinks)
let cleanupParent = tmpRoot.appendingPathComponent("cleanup-apps")
let cleanupApp = cleanupParent.appendingPathComponent("Huma.app")
let cleanupUpdateRoot = cleanupParent.appendingPathComponent(".huma-update")
let retiredDir = cleanupUpdateRoot.appendingPathComponent("retired-99999")
try FileManager.default.createDirectory(at: cleanupApp, withIntermediateDirectories: true)
try FileManager.default.createDirectory(at: retiredDir, withIntermediateDirectories: true)
let keepOutside = tmpRoot.appendingPathComponent("keep-outside")
try FileManager.default.createDirectory(at: keepOutside, withIntermediateDirectories: true)
let symRetired = cleanupUpdateRoot.appendingPathComponent("retired-sym")
try FileManager.default.createSymbolicLink(atPath: symRetired.path, withDestinationPath: keepOutside.path)
let removedRetired = AppUpdater.cleanupRetiredBundles(forBundleURL: cleanupApp)
assertEq(removedRetired, 1, "one real retired dir removed")
assertTrue(!FileManager.default.fileExists(atPath: retiredDir.path), "retired dir deleted")
assertTrue(FileManager.default.fileExists(atPath: keepOutside.path), "external symlink target untouched")

// 17. Rich Markdown release notes formatter & download stats formatter (zero HTML injection)
let formattedNotes = formatMarkdownReleaseNotes(
    "<!-- lang:en -->\\n### What's New\\n- **Fast** \`huma update\` [docs](https://example.com) <script>alert(1)</script>",
    fallback: "None"
)
let plainNotes = formattedNotes.string
assertTrue(plainNotes.contains("What's New"), "heading preserved")
assertTrue(plainNotes.contains("• "), "bullet rendered")
assertTrue(plainNotes.contains("Fast"), "bold text rendered")
assertTrue(plainNotes.contains("huma update"), "inline code rendered")
assertTrue(plainNotes.contains("docs") && !plainNotes.contains("https://example.com"), "link flattened safely")
assertTrue(!plainNotes.contains("<script>") && !plainNotes.contains("<!--"), "HTML tags/comments stripped")

let statsStr = formatDownloadStatsLine(DownloadProgressSnapshot(
    version: "0.2.7",
    bytesDownloaded: 12_687_769,
    totalBytes: 29_779_558,
    bytesPerSecond: 5_452_595,
    attempt: 1,
    maxAttempts: 5
))
assertTrue(statsStr.contains("43%") && statsStr.contains("MB") && statsStr.contains("MB/s"), "download stats formatted cleanly: \\(statsStr)")

print("ALL_UPDATER_UNIT_TESTS_OK")
`,
      "utf-8",
    );

    runChecked(
      [
        swiftc,
        "-swift-version",
        "6",
        "-warnings-as-errors",
        "-framework",
        "AppKit",
        "-framework",
        "CoreGraphics",
        libPath,
        MACOS_APP_SWIFT_UPDATER,
        MACOS_APP_SWIFT_WINDOW,
        harnessMainPath,
        "-o",
        harnessBin,
      ],
      "compile AppUpdater unit harness",
    );
    const out = runChecked([harnessBin], "run AppUpdater unit harness");
    expect(out.trim()).toBe("ALL_UPDATER_UNIT_TESTS_OK");
  }, 45_000);

  test("executes full hermetic E2E self-update against local mock GitHub API server (macOS)", async () => {
    if (process.platform !== "darwin") {
      return;
    }
    const swiftc = resolveTool("swiftc", "/usr/bin/swiftc");
    const codesign = resolveTool("codesign", "/usr/bin/codesign");
    if (!swiftc || !codesign) {
      return;
    }

    const workDir = createTempDir("huma-self-update-e2e-");
    const compiledBin = join(workDir, "Huma");
    const targetAssetName = targetZipAssetNameForHost();

    // Compile the actual HumaBar binary
    runChecked(
      [
        swiftc,
        "-swift-version",
        "6",
        "-warnings-as-errors",
        "-framework",
        "AppKit",
        "-framework",
        "CoreGraphics",
        ...listSwiftSources(),
        "-o",
        compiledBin,
      ],
      "compile Huma binary for E2E",
    );
    chmodSync(compiledBin, 0o755);

    // Prepare mock releases:
    // 1) Valid signed v9.9.9 Huma.app
    const validReleaseDir = join(workDir, "release-9.9.9");
    mkdirSync(validReleaseDir, { recursive: true });
    const validPkg = buildMockSignedAppBundle({
      parentDir: validReleaseDir,
      executableSourcePath: compiledBin,
      version: "9.9.9",
      bundleId: "dev.huma.menubar",
      cliVersionOutput: "9.9.9",
    });

    // 2) Signed bundle with WRONG CFBundleIdentifier
    const badIdDir = join(workDir, "release-bad-id");
    mkdirSync(badIdDir, { recursive: true });
    const badIdPkg = buildMockSignedAppBundle({
      parentDir: badIdDir,
      executableSourcePath: compiledBin,
      version: "9.9.9",
      bundleId: "com.evil.impostor",
    });

    // 3) Signed bundle with WRONG version (0.2.6 when release says 9.9.9)
    const badVerDir = join(workDir, "release-bad-ver");
    mkdirSync(badVerDir, { recursive: true });
    const badVerPkg = buildMockSignedAppBundle({
      parentDir: badVerDir,
      executableSourcePath: compiledBin,
      version: "0.2.6",
      bundleId: "dev.huma.menubar",
    });

    // 4) Tampered bundle (modified after signing -> codesign verify must fail)
    const tamperedDir = join(workDir, "release-tampered");
    mkdirSync(tamperedDir, { recursive: true });
    const tamperedPkg = buildMockSignedAppBundle({
      parentDir: tamperedDir,
      executableSourcePath: compiledBin,
      version: "9.9.9",
      bundleId: "dev.huma.menubar",
      tamperAfterSign: true,
    });

    // 5) Signed bundle missing Contents/Resources/bin/huma (P0 #2 regression)
    const missingCliDir = join(workDir, "release-missing-cli");
    mkdirSync(missingCliDir, { recursive: true });
    const missingCliPkg = buildMockSignedAppBundle({
      parentDir: missingCliDir,
      executableSourcePath: compiledBin,
      version: "9.9.9",
      bundleId: "dev.huma.menubar",
      omitBundledCli: true,
    });

    const releaseBody = [
      "<!-- lang:en -->",
      "### What's New",
      "",
      "- **Native In-App Self-Update**: One-click verified update in Huma.app.",
      "- **SHA-256 & Codesign Guard**: Fail-closed verification before swap.",
      "<!-- /lang:en -->",
      "",
      "---",
      "",
      "<!-- lang:zh-CN -->",
      "### 更新内容",
      "",
      "- **应用内原生一键更新**：Huma.app 支持原生下载校验与自动重启。",
      "- **SHA-256 与签名校验**：替换前严格失败关闭校验。",
      "<!-- /lang:zh-CN -->",
    ].join("\n");

    let secondaryAuthHeader: string | null = "NOT_CALLED";
    let primaryAuthHeader: string | null = "NOT_CALLED";

    // Secondary loopback server (different port => cross-origin!)
    const secondaryServer = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch(req) {
        const url = new URL(req.url);
        if (url.pathname === "/cross-origin-release") {
          secondaryAuthHeader = req.headers.get("authorization");
          return Response.json({
            tag_name: "v9.9.9",
            name: "Huma v9.9.9",
            body: releaseBody,
            published_at: "2026-12-02T08:00:00Z",
            html_url: "https://github.com/langchou/huma/releases/tag/v9.9.9",
            prerelease: false,
            assets: [],
          });
        }
        return new Response("Not Found", { status: 404 });
      },
    });
    activeServers.push(secondaryServer);

    type ScenarioMode =
      | "valid"
      | "valid-latest-json-sha256sums-range"
      | "zip-404"
      | "bad-206-then-200"
      | "bad-sha256"
      | "missing-checksum-file"
      | "missing-checksum-entry"
      | "bad-bundle-id"
      | "bad-version"
      | "tampered-codesign"
      | "missing-bundled-cli"
      | "cross-origin-redirect"
      | "too-many-redirects"
      | "insecure-redirect";

    let mode: ScenarioMode = "valid";
    let rangeResumeDropOnce = true;
    let sawRangeRequestHeader = false;
    let bad206Stage = 0;
    let sawResetAfterBad206WithoutRange = false;
    let directZip404Hits = 0;
    let brokenMirrorHits = 0;
    let brokenMirrorPaths: string[] = [];
    let mirrorBehavior: "502" | "404" | "corrupt-html-200" | "insecure-redirect" = "502";

    // Broken/hostile mirror server to prove mirror isolation, immediate 404 failover,
    // corrupt HTTP 200 HTML failover, and redirect security failover to direct origin.
    const brokenMirrorServer = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch(req): Response {
        brokenMirrorHits += 1;
        brokenMirrorPaths.push(new URL(req.url).pathname);
        if (mirrorBehavior === "404") {
          return new Response("Not Found", { status: 404 });
        }
        if (mirrorBehavior === "corrupt-html-200") {
          const html = "<html><body>Mirror blocked</body></html>";
          return new Response(html, {
            status: 200,
            headers: { "Content-Type": "text/html", "Content-Length": String(html.length) },
          });
        }
        if (mirrorBehavior === "insecure-redirect") {
          return Response.redirect("http://example.com/evil-mirror.zip", 302);
        }
        return new Response("Bad Gateway", { status: 502 });
      },
    });
    activeServers.push(brokenMirrorServer);

    const primaryServer = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch(req): Response {
        const url = new URL(req.url);
        const origin = url.origin;

        if (url.pathname === "/repos/langchou/huma/releases/latest") {
          primaryAuthHeader = req.headers.get("authorization");

          if (mode === "valid-latest-json-sha256sums-range") {
            // Simulate GitHub API rate limit -> client must fall back cleanly to latest.json
            return Response.json({ message: "API rate limit exceeded" }, { status: 403 });
          }

          if (mode === "cross-origin-redirect") {
            return Response.redirect(
              `http://127.0.0.1:${secondaryServer.port}/cross-origin-release`,
              302,
            );
          }
          if (mode === "too-many-redirects") {
            return Response.redirect(`${origin}/redir/1`, 302);
          }
          if (mode === "insecure-redirect") {
            return Response.redirect("http://example.com/evil-release.json", 302);
          }

          const realZipSize = readFileSync(validPkg.zipPath).byteLength;
          const assets: Array<{
            name: string;
            browser_download_url: string;
            size: number;
            content_type: string;
          }> = [
            {
              name: targetAssetName,
              browser_download_url: `${origin}/assets/${targetAssetName}`,
              size: mode === "bad-206-then-200" ? realZipSize : 1024,
              content_type: "application/zip",
            },
          ];
          if (mode !== "missing-checksum-file") {
            assets.push({
              name: "checksums-macos-app.txt",
              browser_download_url: `${origin}/assets/checksums-macos-app.txt`,
              size: 128,
              content_type: "text/plain",
            });
          }

          return Response.json({
            tag_name: "v9.9.9",
            name: "Huma v9.9.9",
            body: releaseBody,
            published_at: "2026-12-02T08:00:00Z",
            html_url: "https://github.com/langchou/huma/releases/tag/v9.9.9",
            prerelease: false,
            assets,
          });
        }

        if (url.pathname === "/releases/latest/download/latest.json") {
          const zipSize = readFileSync(validPkg.zipPath).byteLength;
          return Response.json({
            schemaVersion: 1,
            version: "9.9.9",
            tag: "v9.9.9",
            name: "Huma v9.9.9",
            publishedAt: "2026-12-02T08:00:00Z",
            releaseUrl: "https://github.com/langchou/huma/releases/tag/v9.9.9",
            notes: releaseBody,
            notesByLocale: {
              en: "### What's New\n- Static manifest & Range resume",
              "zh-CN": "### 更新内容\n- 静态清单与断点续传",
            },
            checksumsFile: "SHA256SUMS",
            assets: {
              [targetAssetName]: {
                url: `${origin}/assets/${targetAssetName}`,
                size: zipSize,
                sha256: validPkg.sha256,
              },
            },
          });
        }

        if (url.pathname === "/assets/SHA256SUMS") {
          return new Response(`${validPkg.sha256}  ${targetAssetName}\n`);
        }

        if (url.pathname.startsWith("/redir/")) {
          const hop = Number.parseInt(url.pathname.slice("/redir/".length), 10);
          return Response.redirect(`${origin}/redir/${hop + 1}`, 302);
        }

        if (url.pathname === "/assets/checksums-macos-app.txt") {
          if (mode === "bad-sha256") {
            return new Response(`${"0".repeat(64)}  ${targetAssetName}\n`);
          }
          if (mode === "missing-checksum-entry") {
            return new Response(`${"f".repeat(64)}  Huma-darwin-other.zip\n`);
          }
          const activeHash =
            mode === "bad-bundle-id"
              ? badIdPkg.sha256
              : mode === "bad-version"
                ? badVerPkg.sha256
                : mode === "tampered-codesign"
                  ? tamperedPkg.sha256
                  : mode === "missing-bundled-cli"
                    ? missingCliPkg.sha256
                    : validPkg.sha256;
          return new Response(`${activeHash}  ${targetAssetName}\n`);
        }

        if (url.pathname === `/assets/${targetAssetName}`) {
          if (mode === "zip-404") {
            directZip404Hits += 1;
            return new Response("Not Found", { status: 404 });
          }

          if (mode === "bad-206-then-200") {
            const fullBytes = readFileSync(validPkg.zipPath);
            const total = fullBytes.byteLength;
            const rangeHeader = req.headers.get("range");
            bad206Stage += 1;
            if (bad206Stage === 1) {
              // Drop mid-stream so client retains `.part` and attempts Range resume
              const half = Math.max(1024, Math.floor(total / 2));
              const firstHalf = fullBytes.subarray(0, half);
              const truncatedStream = new ReadableStream<Uint8Array>({
                async start(controller) {
                  controller.enqueue(firstHalf);
                  await Bun.sleep(20);
                  controller.close();
                },
              });
              return new Response(truncatedStream, {
                status: 200,
                headers: {
                  "Content-Type": "application/zip",
                  "Content-Length": String(total),
                },
              });
            }
            if (bad206Stage === 2 && rangeHeader) {
              // Return HTTP 206 with bogus mismatched Content-Range; client MUST NOT corrupt `.part`
              // and MUST delete `.part` and retry cleanly from byte 0 without `Range`.
              const badSlice = fullBytes.subarray(128, 256);
              return new Response(badSlice, {
                status: 206,
                headers: {
                  "Content-Type": "application/zip",
                  "Content-Length": String(badSlice.byteLength),
                  "Content-Range": `bytes 999999-1000126/${total}`,
                },
              });
            }
            if (!rangeHeader) {
              sawResetAfterBad206WithoutRange = true;
            }
            return new Response(fullBytes, {
              status: 200,
              headers: {
                "Content-Type": "application/zip",
                "Content-Length": String(total),
              },
            });
          }

          if (mode === "valid-latest-json-sha256sums-range") {
            const fullBytes = readFileSync(validPkg.zipPath);
            const total = fullBytes.byteLength;
            const rangeHeader = req.headers.get("range");
            if (rangeHeader && rangeHeader.startsWith("bytes=")) {
              sawRangeRequestHeader = true;
              const startStr = rangeHeader.slice("bytes=".length).split("-")[0] ?? "0";
              const start = Number.parseInt(startStr, 10);
              if (!Number.isFinite(start) || start < 0 || start >= total) {
                return new Response("Range Not Satisfiable", {
                  status: 416,
                  headers: { "Content-Range": `bytes */${total}` },
                });
              }
              const tail = fullBytes.subarray(start);
              return new Response(tail, {
                status: 206,
                headers: {
                  "Content-Type": "application/zip",
                  "Content-Length": String(tail.byteLength),
                  "Content-Range": `bytes ${start}-${total - 1}/${total}`,
                },
              });
            }
            if (rangeResumeDropOnce) {
              rangeResumeDropOnce = false;
              const half = Math.max(1024, Math.floor(total / 2));
              const firstHalf = fullBytes.subarray(0, half);
              // Stream first half with full Content-Length then close stream cleanly to trigger Range resume
              const truncatedStream = new ReadableStream<Uint8Array>({
                async start(controller) {
                  controller.enqueue(firstHalf);
                  await Bun.sleep(20);
                  controller.close();
                },
              });
              return new Response(truncatedStream, {
                status: 200,
                headers: {
                  "Content-Type": "application/zip",
                  "Content-Length": String(total),
                },
              });
            }
            return new Response(fullBytes, {
              status: 200,
              headers: {
                "Content-Type": "application/zip",
                "Content-Length": String(total),
              },
            });
          }

          const activeZip =
            mode === "bad-bundle-id"
              ? badIdPkg.zipPath
              : mode === "bad-version"
                ? badVerPkg.zipPath
                : mode === "tampered-codesign"
                  ? tamperedPkg.zipPath
                  : mode === "missing-bundled-cli"
                    ? missingCliPkg.zipPath
                    : validPkg.zipPath;
          return new Response(Bun.file(activeZip));
        }

        return new Response("Not Found", { status: 404 });
      },
    });
    activeServers.push(primaryServer);

    const apiBase = `http://127.0.0.1:${primaryServer.port}`;
    const humaHome = join(workDir, "huma-home");
    mkdirSync(humaHome, { recursive: true });

    const baseEnv = {
      ...process.env,
      HUMA_HOME: humaHome,
      HUMA_LANG: "en",
      HUMA_VERSION: "0.2.6",
      HUMA_REPO: "langchou/huma",
      HUMA_RELEASES_API_URL: apiBase,
    };

    // --- 1. Update check discovers v9.9.9, parses bilingual What's New, and writes update-check.json ---
    mode = "valid";
    const checkEn = await runAsync([compiledBin, "--self-update-check"], {
      ...baseEnv,
      HUMA_LANG: "en",
    });
    if (checkEn.exitCode !== 0) {
      throw new Error(`--self-update-check (en) failed:\n${checkEn.stderr}`);
    }
    expect(checkEn.exitCode).toBe(0);
    const checkEnJson = JSON.parse(checkEn.stdout) as {
      currentVersion: string;
      latestVersion: string;
      tagName: string;
      updateAvailable: boolean;
      localizedNotes: string;
      highlights: string[];
      cachePath: string;
    };
    expect(checkEnJson.currentVersion).toBe("0.2.6");
    expect(checkEnJson.latestVersion).toBe("9.9.9");
    expect(checkEnJson.tagName).toBe("v9.9.9");
    expect(checkEnJson.updateAvailable).toBe(true);
    expect(checkEnJson.localizedNotes).toContain("Native In-App Self-Update");
    expect(checkEnJson.localizedNotes).not.toContain("应用内原生一键更新");
    expect(checkEnJson.highlights.length).toBeGreaterThanOrEqual(1);

    // Verify CLI's readUpdateCheckCache reads the exact JSON written by Swift
    const cliParsedCache = readUpdateCheckCache(humaHome);
    expect(cliParsedCache).not.toBeNull();
    expect(cliParsedCache?.latestVersion).toBe("9.9.9");
    expect(cliParsedCache?.tagName).toBe("v9.9.9");
    expect(cliParsedCache?.releaseUrl).toBe("https://github.com/langchou/huma/releases/tag/v9.9.9");
    expect(cliParsedCache?.releaseNotes).toContain("<!-- lang:zh-CN -->");

    // Also verify zh-CN extraction
    const checkZh = await runAsync([compiledBin, "--self-update-check"], {
      ...baseEnv,
      HUMA_LANG: "zh-CN",
    });
    expect(checkZh.exitCode).toBe(0);
    const checkZhJson = JSON.parse(checkZh.stdout) as { localizedNotes: string };
    expect(checkZhJson.localizedNotes).toContain("应用内原生一键更新");
    expect(checkZhJson.localizedNotes).not.toContain("Native In-App Self-Update");

    // --- 2. Redirect security: cross-origin strips Authorization, max redirects & insecure redirect rejected ---
    mode = "cross-origin-redirect";
    primaryAuthHeader = "NOT_CALLED";
    secondaryAuthHeader = "NOT_CALLED";
    const redirAuthRes = await runAsync([compiledBin, "--self-update-check"], {
      ...baseEnv,
      HUMA_GITHUB_TOKEN: "test-secret-token",
    });
    if (redirAuthRes.exitCode !== 0) {
      throw new Error(`cross-origin redirect check failed:\n${redirAuthRes.stderr}`);
    }
    expect(redirAuthRes.exitCode).toBe(0);
    expect(primaryAuthHeader).toBe("Bearer test-secret-token");
    expect(secondaryAuthHeader).toBeNull();

    mode = "too-many-redirects";
    const tooManyRes = await runAsync([compiledBin, "--self-update-check"], baseEnv);
    expect(tooManyRes.exitCode).not.toBe(0);
    expect(tooManyRes.stderr).toContain("Too many redirects");

    mode = "insecure-redirect";
    const insecureRes = await runAsync([compiledBin, "--self-update-check"], baseEnv);
    expect(insecureRes.exitCode).not.toBe(0);
    expect(insecureRes.stderr).toContain("insecure");

    // Create a temp installed target Huma.app (v0.2.6) + temp ~/.local/bin/huma (v0.2.6)
    const installDir = join(workDir, "Applications");
    mkdirSync(installDir, { recursive: true });
    const installedPkg = buildMockSignedAppBundle({
      parentDir: installDir,
      executableSourcePath: compiledBin,
      version: "0.2.6",
      bundleId: "dev.huma.menubar",
      cliVersionOutput: "0.2.6",
    });
    const targetAppPath = installedPkg.appPath;
    const targetPlistPath = join(targetAppPath, "Contents", "Info.plist");

    const localBinDir = join(workDir, "local-bin");
    mkdirSync(localBinDir, { recursive: true });
    const localCliPath = join(localBinDir, "huma");
    writeFileSync(localCliPath, '#!/bin/sh\necho "0.2.6"\n', "utf-8");
    chmodSync(localCliPath, 0o755);

    // --- 3. Fail-closed rejections leave targetAppPath (0.2.6) completely untouched ---
    const failCases: Array<{ scenario: ScenarioMode; expectedErr: RegExp }> = [
      { scenario: "bad-sha256", expectedErr: /SHA-256|checksum/i },
      { scenario: "missing-checksum-file", expectedErr: /checksums-macos-app\.txt/i },
      { scenario: "missing-checksum-entry", expectedErr: /does not contain an entry/i },
      { scenario: "bad-bundle-id", expectedErr: /CFBundleIdentifier/i },
      { scenario: "bad-version", expectedErr: /Version mismatch/i },
      { scenario: "tampered-codesign", expectedErr: /code signature/i },
      { scenario: "missing-bundled-cli", expectedErr: /Contents\/Resources\/bin\/huma/i },
    ];

    // Also verify P1 #4 CLI tag traversal and downgrade guard
    mode = "valid";
    const traversalRes = await runAsync(
      [
        compiledBin,
        "--self-update-stage-and-swap",
        targetAppPath,
        "--no-relaunch",
        "--tag",
        "../../../attacker/repo/releases/latest",
      ],
      { ...baseEnv, HUMA_LANG: "en" },
    );
    expect(traversalRes.exitCode).not.toBe(0);
    expect(traversalRes.stderr).toMatch(/Invalid release tag/i);

    const downgradeRes = await runAsync(
      [
        compiledBin,
        "--self-update-stage-and-swap",
        targetAppPath,
        "--no-relaunch",
      ],
      { ...baseEnv, HUMA_VERSION: "10.0.0", HUMA_LANG: "en" },
    );
    expect(downgradeRes.exitCode).not.toBe(0);
    expect(downgradeRes.stderr).toMatch(/Refusing to install version/i);

    for (const tc of failCases) {
      mode = tc.scenario;
      const res = await runAsync(
        [
          compiledBin,
          "--self-update-stage-and-swap",
          targetAppPath,
          "--no-relaunch",
          "--local-cli-path",
          localCliPath,
        ],
        { ...baseEnv, HUMA_LANG: "en" },
      );
      expect(res.exitCode).not.toBe(0);
      expect(res.stderr).toMatch(tc.expectedErr);
      // Target Huma.app MUST remain untouched at 0.2.6
      const plistAfter = readFileSync(targetPlistPath, "utf-8");
      expect(plistAfter).toContain("<string>0.2.6</string>");
      expect(runChecked([localCliPath], "local cli untouched").trim()).toBe("0.2.6");
    }

    // --- 3b. Audit P0/P1 regression scenarios ---
    // (a) P0 #2: Direct HTTP 404 surfaces true `HTTP 404` immediately (NOT retryable `"cancelled"`!)
    mode = "zip-404";
    directZip404Hits = 0;
    const direct404Res = await runAsync(
      [
        compiledBin,
        "--self-update-stage-and-swap",
        targetAppPath,
        "--no-relaunch",
      ],
      {
        ...baseEnv,
        HUMA_LANG: "en",
        HUMA_UPDATE_RETRY_DELAY_MS: "20",
      },
    );
    expect(direct404Res.exitCode).not.toBe(0);
    expect(direct404Res.stderr).toMatch(/404/);
    expect(direct404Res.stderr.toLowerCase()).not.toContain("cancelled");
    expect(directZip404Hits).toBe(1);

    // (b) P0 #1 + P0 #2 + P0 #3: Mirror 404 fails over immediately in 1 hit (never receives SHA256SUMS),
    //     and bad HTTP 206 Content-Range resets `.part` cleanly and succeeds from byte 0!
    const bad206Dir = join(workDir, "install-bad206");
    mkdirSync(bad206Dir, { recursive: true });
    const bad206Target = buildMockSignedAppBundle({
      parentDir: bad206Dir,
      executableSourcePath: compiledBin,
      version: "0.2.6",
      bundleId: "dev.huma.menubar",
    });
    mode = "bad-206-then-200";
    mirrorBehavior = "404";
    brokenMirrorHits = 0;
    brokenMirrorPaths = [];
    bad206Stage = 0;
    sawResetAfterBad206WithoutRange = false;
    const bad206Res = await runAsync(
      [
        compiledBin,
        "--self-update-stage-and-swap",
        bad206Target.appPath,
        "--no-relaunch",
      ],
      {
        ...baseEnv,
        HUMA_LANG: "en",
        HUMA_UPDATE_MIRROR: `http://127.0.0.1:${brokenMirrorServer.port}`,
        HUMA_UPDATE_RETRY_DELAY_MS: "20",
      },
    );
    if (bad206Res.exitCode !== 0) {
      throw new Error(`bad206Res failed (exit ${bad206Res.exitCode}):\nSTDOUT:\n${bad206Res.stdout}\nSTDERR:\n${bad206Res.stderr}`);
    }
    expect(bad206Res.exitCode).toBe(0);
    expect(brokenMirrorHits).toBe(1);
    expect(brokenMirrorPaths.some((p) => p.includes("checksums") || p.includes("SHA256SUMS") || p.includes("latest.json"))).toBe(false);
    expect(sawResetAfterBad206WithoutRange).toBe(true);

    // (c) P1 #4: Mirror HTTP 200 corrupt/HTML page triggers SHA-256 failover directly to canonical origin
    const htmlMirrorDir = join(workDir, "install-html-mirror");
    mkdirSync(htmlMirrorDir, { recursive: true });
    const htmlMirrorTarget = buildMockSignedAppBundle({
      parentDir: htmlMirrorDir,
      executableSourcePath: compiledBin,
      version: "0.2.6",
      bundleId: "dev.huma.menubar",
    });
    mode = "valid";
    mirrorBehavior = "corrupt-html-200";
    brokenMirrorHits = 0;
    brokenMirrorPaths = [];
    const htmlMirrorRes = await runAsync(
      [
        compiledBin,
        "--self-update-stage-and-swap",
        htmlMirrorTarget.appPath,
        "--no-relaunch",
      ],
      {
        ...baseEnv,
        HUMA_LANG: "en",
        HUMA_UPDATE_MIRROR: `http://127.0.0.1:${brokenMirrorServer.port}`,
        HUMA_UPDATE_RETRY_DELAY_MS: "20",
      },
    );
    expect(htmlMirrorRes.exitCode).toBe(0);
    expect(brokenMirrorHits).toBe(1);
    expect(brokenMirrorPaths.some((p) => p.includes("checksums") || p.includes("SHA256SUMS"))).toBe(false);

    // (d) P1 #4: Mirror insecure redirect (302 -> http://example.com) fails over cleanly to direct origin
    const redirMirrorDir = join(workDir, "install-redir-mirror");
    mkdirSync(redirMirrorDir, { recursive: true });
    const redirMirrorTarget = buildMockSignedAppBundle({
      parentDir: redirMirrorDir,
      executableSourcePath: compiledBin,
      version: "0.2.6",
      bundleId: "dev.huma.menubar",
    });
    mode = "valid";
    mirrorBehavior = "insecure-redirect";
    brokenMirrorHits = 0;
    const redirMirrorRes = await runAsync(
      [
        compiledBin,
        "--self-update-stage-and-swap",
        redirMirrorTarget.appPath,
        "--no-relaunch",
      ],
      {
        ...baseEnv,
        HUMA_LANG: "en",
        HUMA_UPDATE_MIRROR: `http://127.0.0.1:${brokenMirrorServer.port}`,
        HUMA_UPDATE_RETRY_DELAY_MS: "20",
      },
    );
    expect(redirMirrorRes.exitCode).toBe(0);
    expect(brokenMirrorHits).toBe(1);

    // --- 4. Valid end-to-end atomic swap via latest.json fallback (API 403), unified SHA256SUMS,
    //        broken-mirror failover, HTTP Range resume (206), non-.app payload, retire-not-delete,
    //        relaunch.log diagnostics, and next-boot retired bundle cleanup ---
    mode = "valid-latest-json-sha256sums-range";
    mirrorBehavior = "502";
    rangeResumeDropOnce = true;
    sawRangeRequestHeader = false;
    brokenMirrorHits = 0;
    brokenMirrorPaths = [];
    const swapRes = await runAsync(
      [
        compiledBin,
        "--self-update-stage-and-swap",
        targetAppPath,
        "--no-relaunch",
        "--local-cli-path",
        localCliPath,
      ],
      {
        ...baseEnv,
        HUMA_LANG: "en",
        HUMA_UPDATE_MIRROR: `http://127.0.0.1:${brokenMirrorServer.port}`,
        HUMA_UPDATE_RETRY_DELAY_MS: "20",
      },
    );
    if (swapRes.exitCode !== 0) {
      throw new Error(
        `Valid self-update swap failed (exit ${swapRes.exitCode}):\nSTDOUT:\n${swapRes.stdout}\nSTDERR:\n${swapRes.stderr}`,
      );
    }
    const swapJson = JSON.parse(swapRes.stdout) as {
      targetAppPath: string;
      stagedAppPath: string;
      stagingRootPath: string;
      version: string;
      sha256: string;
      cliSynced: boolean;
      relaunch: boolean;
    };
    expect(swapJson.version).toBe("9.9.9");
    expect(swapJson.sha256).toBe(validPkg.sha256);
    expect(swapJson.cliSynced).toBe(true);
    expect(swapJson.relaunch).toBe(false);
    // Staged payload MUST live under .huma-update/payload and NEVER end in .app
    expect(swapJson.stagedAppPath.endsWith("/.huma-update/payload")).toBe(true);
    expect(swapJson.stagedAppPath.endsWith(".app")).toBe(false);
    // Verify mirror failover + HTTP Range 206 resume actually exercised AND mirror never received integrity metadata
    expect(brokenMirrorHits).toBeGreaterThanOrEqual(1);
    expect(brokenMirrorPaths.some((p) => p.includes("SHA256SUMS") || p.includes("latest.json"))).toBe(false);
    expect(sawRangeRequestHeader).toBe(true);

    // Wait for detached /bin/sh swap helper to see PID exit, perform atomic swap, and retire old bundle
    const swapped = await waitForCondition(() => {
      if (existsSync(swapJson.stagedAppPath)) {
        return false;
      }
      if (!existsSync(targetPlistPath)) {
        return false;
      }
      try {
        return readFileSync(targetPlistPath, "utf-8").includes("<string>9.9.9</string>");
      } catch {
        return false;
      }
    });
    expect(swapped).toBe(true);

    // Verify swapped Huma.app metadata, signature, synced CLI, relaunch.log, and retire-not-delete bundle
    const updatedPlist = readFileSync(targetPlistPath, "utf-8");
    expect(updatedPlist).toContain("<string>9.9.9</string>");
    expect(updatedPlist).toContain("<string>dev.huma.menubar</string>");
    runChecked([codesign, "--verify", "--deep", "--strict", targetAppPath], "verify swapped Huma.app");

    expect(runChecked([localCliPath], "verify synced local CLI").trim()).toBe("9.9.9");

    const relaunchLogPath = join(humaHome, "relaunch.log");
    expect(existsSync(relaunchLogPath)).toBe(true);
    expect(readFileSync(relaunchLogPath, "utf-8")).toContain("swap succeeded");

    // Old bundle must be retired inside .huma-update/retired-* (non-.app suffix, NOT deleted before relaunch)
    const updateRootEntries = readdirSync(swapJson.stagingRootPath);
    const retiredEntries = updateRootEntries.filter((e) => e.startsWith("retired-"));
    expect(retiredEntries.length).toBe(1);
    expect(retiredEntries[0]!.endsWith(".app")).toBe(false);

    // Simulate next-boot cleanupRetiredBundles via --self-update-cleanup-retired
    const cleanupRes = await runAsync(
      [compiledBin, "--self-update-cleanup-retired", targetAppPath],
      baseEnv,
    );
    expect(cleanupRes.exitCode).toBe(0);
    const cleanupJson = JSON.parse(cleanupRes.stdout) as { removed: number };
    expect(cleanupJson.removed).toBe(1);
    expect(existsSync(swapJson.stagingRootPath)).toBe(false);

    const remainingEntries = readdirSync(installDir);
    expect(remainingEntries.some((entry) => entry.includes(".backup."))).toBe(false);
  }, 60_000);
});
