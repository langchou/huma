import { randomBytes } from "node:crypto";
import {
  chmodSync,
  closeSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import {
  clearPidFile,
  type DaemonStatusReport,
  type HumaPaths,
  type HumaRepository,
  isProcessAlive,
  readPidFile,
  sha256Hex,
} from "@huma/core";
import {
  type HumaInvocation,
  resolveHumaInvocation,
  startDetachedDaemon,
  stopDaemonProcess,
} from "./daemon.ts";
import { CURRENT_VERSION } from "./update.ts";

export interface MenubarCompileOptions {
  readonly paths: HumaPaths;
  readonly force?: boolean;
  readonly platform?: NodeJS.Platform;
  readonly swiftcBin?: string;
}

export interface MenubarCompileResult {
  readonly binaryPath: string;
  readonly sourceHash: string;
  readonly cached: boolean;
  readonly swiftcPath: string;
}

export interface MenubarStatusReport {
  readonly running: boolean;
  readonly stalePidCleaned: boolean;
  readonly pid: number | null;
  readonly supported: boolean;
  readonly binaryPath: string;
  readonly binaryCached: boolean;
  readonly sourceHash: string;
  readonly logPath: string;
}

export interface StartMenubarOptions {
  readonly humaHome: string;
  readonly harnessHome?: string;
  readonly withDaemon?: boolean;
  readonly intervalMs?: number;
  readonly idleSeconds?: number;
  readonly remoteName?: string | null;
  readonly autoPush?: boolean;
  readonly forceRebuild?: boolean;
  readonly entryScript?: string;
  readonly platform?: NodeJS.Platform;
  readonly swiftcBin?: string;
}

export interface StartMenubarResult {
  readonly menubar: MenubarStatusReport;
  readonly daemon: DaemonStatusReport | null;
  readonly compiled: boolean;
}

export interface StopMenubarResult {
  readonly stopped: boolean;
  readonly wasRunning: boolean;
  readonly pid: number | null;
  readonly daemonStopped?: boolean;
}

export const MENUBAR_SWIFT_SOURCE = `import AppKit
import Darwin
import Foundation

// MARK: - Configuration

struct AppConfig: Sendable {
    let humaHome: String
    let humaBin: String
    let humaScript: String?
    let harnessHome: String?
    let currentVersion: String
    let pidFile: String

    var daemonStatePath: String { (humaHome as NSString).appendingPathComponent("daemon-state.json") }
    var daemonPidPath: String { (humaHome as NSString).appendingPathComponent("daemon.pid") }
    var daemonLogPath: String { (humaHome as NSString).appendingPathComponent("daemon.log") }
    var configPath: String { (humaHome as NSString).appendingPathComponent("config.json") }
    var updateCachePath: String { (humaHome as NSString).appendingPathComponent("update-check.json") }

    var launchAgentDaemonPlistPath: String {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        return (home as NSString).appendingPathComponent("Library/LaunchAgents/dev.huma.daemon.plist")
    }

    var isCustomHome: Bool {
        let defaultHome = (FileManager.default.homeDirectoryForCurrentUser.path as NSString)
            .appendingPathComponent(".huma")
        return URL(fileURLWithPath: humaHome).standardizedFileURL.path != URL(fileURLWithPath: defaultHome).standardizedFileURL.path
    }

    func humaArguments(_ subArgs: [String]) -> [String] {
        var args: [String] = []
        if let script = humaScript, !script.isEmpty {
            args.append(script)
        }
        if isCustomHome {
            args.append(contentsOf: ["--home", humaHome])
        }
        if let hh = harnessHome, !hh.isEmpty {
            args.append(contentsOf: ["--harness-home", hh])
        }
        args.append(contentsOf: subArgs)
        return args
    }

    func subprocessEnvironment() -> [String: String] {
        var env = ProcessInfo.processInfo.environment
        env["HUMA_HOME"] = humaHome
        env["NO_COLOR"] = "1"
        if let hh = harnessHome, !hh.isEmpty {
            env["HUMA_HARNESS_HOME"] = hh
        }
        let binDir = (humaBin as NSString).deletingLastPathComponent
        let defaultPath = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        let currentPath = env["PATH"] ?? defaultPath
        if !currentPath.split(separator: ":").contains(Substring(binDir)) {
            env["PATH"] = "\\(binDir):\\(currentPath)"
        }
        return env
    }

    static func parse() -> AppConfig {
        let env = ProcessInfo.processInfo.environment
        let args = CommandLine.arguments

        func flagValue(_ name: String) -> String? {
            guard let idx = args.firstIndex(of: name), idx + 1 < args.count else { return nil }
            return args[idx + 1]
        }

        let defaultHome = (FileManager.default.homeDirectoryForCurrentUser.path as NSString)
            .appendingPathComponent(".huma")
        let home = flagValue("--home") ?? env["HUMA_HOME"] ?? defaultHome
        let bin = flagValue("--huma-bin") ?? env["HUMA_BIN"] ?? "/usr/local/bin/huma"
        let script = flagValue("--huma-script") ?? env["HUMA_SCRIPT"]
        let harnessHome = flagValue("--harness-home") ?? env["HUMA_HARNESS_HOME"]
        let version = flagValue("--version") ?? env["HUMA_VERSION"] ?? "0.0.0"
        let pidFile = flagValue("--pid-file") ?? (home as NSString).appendingPathComponent("menubar.pid")

        return AppConfig(
            humaHome: home,
            humaBin: bin,
            humaScript: (script?.isEmpty == false) ? script : nil,
            harnessHome: (harnessHome?.isEmpty == false) ? harnessHome : nil,
            currentVersion: version,
            pidFile: pidFile
        )
    }
}

// MARK: - Models

struct DaemonStateModel: Decodable, Sendable {
    let status: String?
    let pid: Int32?
    let intervalMs: Double?
    let remoteName: String?
    let autoPush: Bool?
    let totalTicks: Int?
    let totalCommits: Int?
    let totalSyncs: Int?
    let lastTickAt: String?
    let lastError: String?
    let phase: String?
    let paused: Bool?
    let idleSeconds: Double?
    let pendingUpload: Bool?
    let pendingUploadCommits: Int?
    let lastActivityAt: String?
    let lastUploadAt: String?
    let trackedSessionsCount: Int?
}

struct RemoteConfigModel: Decodable, Sendable {
    let url: String?
    let kind: String?
}

struct HumaConfigModel: Decodable, Sendable {
    let deviceId: String?
    let defaultRemote: String?
    let language: String?
    let remotes: [String: RemoteConfigModel]?
}

struct UpdateCheckModel: Decodable, Sendable {
    let checkedAt: String?
    let latestVersion: String?
    let tagName: String?
    let releaseUrl: String?
}

struct SessionMetaModel: Decodable, Sendable {
    let slug: String
    let title: String
    let sourceHarness: String
    let updatedAt: String
}

struct SessionSummaryModel: Decodable, Sendable {
    let projectFingerprint: String?
    let projectName: String?
    let meta: SessionMetaModel
    let turnCount: Int?
    let artifactCount: Int?
}

struct ListSessionsOutputModel: Decodable, Sendable {
    let sessions: [SessionSummaryModel]?
}

// MARK: - Localization

enum AppLocale: Sendable {
    case en
    case zhCN

    static func detect(configLanguage: String?) -> AppLocale {
        let env = ProcessInfo.processInfo.environment
        if let envLang = env["HUMA_LANG"], !envLang.isEmpty {
            return fromTag(envLang)
        }
        if let cfgLang = configLanguage, !cfgLang.isEmpty {
            return fromTag(cfgLang)
        }
        if let first = Locale.preferredLanguages.first {
            return fromTag(first)
        }
        return .en
    }

    private static func fromTag(_ raw: String) -> AppLocale {
        let lower = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if lower == "zh" || lower.hasPrefix("zh-") || lower.hasPrefix("zh_") {
            return .zhCN
        }
        return .en
    }
}

struct L10n: Sendable {
    let locale: AppLocale

    var isZh: Bool { locale == .zhCN }

    func synced(_ count: Int) -> String {
        isZh ? "已同步 · \\(count) 个会话" : "Synced · \\(count) \\(count == 1 ? "session" : "sessions")"
    }

    func waitingForIdle(_ commits: Int) -> String {
        if isZh {
            return commits > 0 ? "等待空闲后上传（\\(commits) 个提交）…" : "等待空闲后上传…"
        }
        return commits > 0
            ? "Waiting for idle to upload (\\(commits) \\(commits == 1 ? "commit" : "commits"))…"
            : "Waiting for idle to upload…"
    }

    var uploading: String { isZh ? "正在上传同步…" : "Uploading…" }
    var snapshotting: String { isZh ? "正在采集本地快照…" : "Snapshotting sessions…" }
    var watching: String { isZh ? "监听会话变化中…" : "Watching session activity…" }

    func paused(_ count: Int) -> String {
        isZh ? "已暂停 · \\(count) 个会话" : "Paused · \\(count) \\(count == 1 ? "session" : "sessions")"
    }

    var daemonStopped: String { isZh ? "后台守护进程未运行" : "Daemon Stopped" }

    func errorStatus(_ msg: String) -> String {
        let trimmed = msg.count > 42 ? String(msg.prefix(42)) + "…" : msg
        return isZh ? "同步异常：\\(trimmed)" : "Error: \\(trimmed)"
    }

    func remoteSummary(_ name: String?, url: String?) -> String {
        guard let name = name, !name.isEmpty else {
            return isZh ? "远端：未配置（仅本地快照）" : "Remote: none (local snapshots only)"
        }
        if let url = url, !url.isEmpty {
            let shortUrl = url.count > 36 ? String(url.prefix(36)) + "…" : url
            return isZh ? "远端：\\(name) · \\(shortUrl)" : "Remote: \\(name) · \\(shortUrl)"
        }
        return isZh ? "远端：\\(name)" : "Remote: \\(name)"
    }

    func lastSyncSuffix(_ relative: String) -> String {
        isZh ? "上次上传：\\(relative)" : "Last upload: \\(relative)"
    }

    func copiedNotice(_ cmd: String) -> String {
        isZh ? "已复制：\\(cmd)" : "Copied: \\(cmd)"
    }

    var syncNow: String { isZh ? "立即同步上传" : "Sync & Upload Now" }
    var syncingNow: String { isZh ? "正在同步…" : "Syncing…" }
    var pauseAutoSync: String { isZh ? "暂停自动同步" : "Pause Auto-Sync" }
    var resumeAutoSync: String { isZh ? "恢复自动同步" : "Resume Auto-Sync" }
    var recentSessions: String { isZh ? "最近会话" : "Recent Sessions" }
    var noSessions: String { isZh ? "暂无已同步会话" : "No sessions yet" }
    var loadingSessions: String { isZh ? "正在加载会话列表…" : "Loading sessions…" }
    var refreshSessions: String { isZh ? "刷新会话列表" : "Refresh Sessions" }

    func updateAvailable(_ ver: String) -> String {
        let display = ver.hasPrefix("v") ? ver : "v\\(ver)"
        return isZh ? "发现新版本：\\(display)" : "Update Available: \\(display)"
    }

    var checkForUpdates: String { isZh ? "检查更新…" : "Check for Updates…" }
    var startAtLogin: String { isZh ? "开机自启动" : "Start at Login" }
    var openDaemonLog: String { isZh ? "查看后台日志" : "Open Daemon Log" }
    var startDaemon: String { isZh ? "启动后台进程" : "Start Daemon" }
    var stopDaemon: String { isZh ? "停止后台进程" : "Stop Daemon" }
    var quitBar: String { isZh ? "退出菜单栏" : "Quit Huma Bar" }

    func relativeTime(_ isoString: String?) -> String? {
        guard let iso = isoString, !iso.isEmpty else { return nil }
        let formatterWithFrac = ISO8601DateFormatter()
        formatterWithFrac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let formatterBasic = ISO8601DateFormatter()
        formatterBasic.formatOptions = [.withInternetDateTime]

        guard let date = formatterWithFrac.date(from: iso) ?? formatterBasic.date(from: iso) else {
            return nil
        }
        let delta = max(0, Int(Date().timeIntervalSince(date)))
        if delta < 15 { return isZh ? "刚刚" : "just now" }
        if delta < 60 { return isZh ? "\\(delta) 秒前" : "\\(delta)s ago" }
        if delta < 3600 {
            let mins = delta / 60
            return isZh ? "\\(mins) 分钟前" : "\\(mins)m ago"
        }
        if delta < 86400 {
            let hours = delta / 3600
            return isZh ? "\\(hours) 小时前" : "\\(hours)h ago"
        }
        let days = delta / 86400
        return isZh ? "\\(days) 天前" : "\\(days)d ago"
    }
}

// MARK: - Helpers

func isPidAlive(_ pid: Int32) -> Bool {
    guard pid > 0 else { return false }
    if kill(pid, 0) == 0 {
        return true
    }
    return errno == EPERM
}

func readPidFromFile(_ path: String) -> Int32? {
    guard let raw = try? String(contentsOfFile: path, encoding: .utf8) else { return nil }
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    guard let parsed = Int32(trimmed), parsed > 0 else { return nil }
    return parsed
}

func decodeJsonFile<T: Decodable>(_ path: String, as type: T.Type) -> T? {
    guard let data = try? Data(contentsOf: URL(fileURLWithPath: path)) else { return nil }
    return try? JSONDecoder().decode(type, from: data)
}

func parseSemverTuple(_ raw: String) -> (Int, Int, Int)? {
    var s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    if s.hasPrefix("v") || s.hasPrefix("V") {
        s.removeFirst()
    }
    if let dashIdx = s.firstIndex(of: "-") {
        s = String(s[..<dashIdx])
    }
    if let plusIdx = s.firstIndex(of: "+") {
        s = String(s[..<plusIdx])
    }
    let parts = s.split(separator: ".")
    guard parts.count >= 3,
          let major = Int(parts[0]),
          let minor = Int(parts[1]),
          let patch = Int(parts[2]) else {
        return nil
    }
    return (major, minor, patch)
}

func isVersionNewer(_ candidate: String, than current: String) -> Bool {
    guard let c = parseSemverTuple(candidate), let cur = parseSemverTuple(current) else {
        return false
    }
    if c.0 != cur.0 { return c.0 > cur.0 }
    if c.1 != cur.1 { return c.1 > cur.1 }
    return c.2 > cur.2
}

func stripControlCharacters(_ str: String) -> String {
    return String(str.unicodeScalars.filter { scalar in
        scalar.value >= 0x20 && scalar.value != 0x7F
    })
}

func shellSingleQuote(_ str: String) -> String {
    return "'" + str.replacingOccurrences(of: "'", with: "'\\\\''") + "'"
}

func isStrictlySafeShellSlug(_ slug: String) -> Bool {
    guard let first = slug.unicodeScalars.first else { return false }
    let isAsciiAlphaNum: (UnicodeScalar) -> Bool = { s in
        (s.value >= 0x30 && s.value <= 0x39)
            || (s.value >= 0x41 && s.value <= 0x5A)
            || (s.value >= 0x61 && s.value <= 0x7A)
    }
    guard isAsciiAlphaNum(first) else { return false }
    return slug.unicodeScalars.allSatisfy { s in
        isAsciiAlphaNum(s) || s == "." || s == "_" || s == "-"
    }
}

func buildSafeCheckoutCommand(slug rawSlug: String, sourceHarness: String) -> String? {
    let cleaned = stripControlCharacters(rawSlug).trimmingCharacters(in: .whitespacesAndNewlines)
    guard !cleaned.isEmpty else { return nil }
    let isAntigravity = sourceHarness == "antigravity"
    if isStrictlySafeShellSlug(cleaned) {
        return isAntigravity
            ? "huma checkout \\(cleaned) --mode native"
            : "huma checkout \\(cleaned)"
    }
    let quoted = shellSingleQuote(cleaned)
    if cleaned.hasPrefix("-") {
        return isAntigravity
            ? "huma checkout --mode native -- \\(quoted)"
            : "huma checkout -- \\(quoted)"
    }
    return isAntigravity
        ? "huma checkout \\(quoted) --mode native"
        : "huma checkout \\(quoted)"
}

func appleScriptStringEscape(_ str: String) -> String {
    return stripControlCharacters(str)
        .replacingOccurrences(of: "\\\\", with: "\\\\\\\\")
        .replacingOccurrences(of: "\\"", with: "\\\\\\"")
}

func safeHttpsReleaseUrl(_ raw: String?) -> URL? {
    guard let raw = raw?.trimmingCharacters(in: .whitespacesAndNewlines),
          !raw.isEmpty,
          let url = URL(string: raw),
          url.scheme?.lowercased() == "https",
          let host = url.host,
          !host.isEmpty else {
        return nil
    }
    return url
}

private final class LockedData: @unchecked Sendable {
    private let lock = NSLock()
    private var storage = Data()

    func set(_ data: Data) {
        lock.lock()
        storage = data
        lock.unlock()
    }

    func get() -> Data {
        lock.lock()
        defer { lock.unlock() }
        return storage
    }
}

func runProcessInBackground(
    executablePath: String,
    arguments: [String],
    environment: [String: String],
    completion: @escaping @Sendable (Int32, String, String) -> Void
) {
    DispatchQueue.global(qos: .utility).async {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: executablePath)
        proc.arguments = arguments
        proc.environment = environment

        let outPipe = Pipe()
        let errPipe = Pipe()
        proc.standardOutput = outPipe
        proc.standardError = errPipe

        do {
            try proc.run()
            let outBox = LockedData()
            let errBox = LockedData()
            let drainGroup = DispatchGroup()
            let outHandle = outPipe.fileHandleForReading
            let errHandle = errPipe.fileHandleForReading

            drainGroup.enter()
            DispatchQueue.global(qos: .utility).async {
                outBox.set(outHandle.readDataToEndOfFile())
                drainGroup.leave()
            }

            drainGroup.enter()
            DispatchQueue.global(qos: .utility).async {
                errBox.set(errHandle.readDataToEndOfFile())
                drainGroup.leave()
            }

            drainGroup.wait()
            proc.waitUntilExit()
            let stdout = String(data: outBox.get(), encoding: .utf8) ?? ""
            let stderr = String(data: errBox.get(), encoding: .utf8) ?? ""
            completion(proc.terminationStatus, stdout, stderr)
        } catch {
            completion(-1, "", error.localizedDescription)
        }
    }
}

// MARK: - Menu Bar Controller

@MainActor
final class HumaMenuBarController: NSObject, NSApplicationDelegate, NSMenuDelegate {
    private let config: AppConfig
    private var statusItem: NSStatusItem?
    private let menu = NSMenu()
    private var pollTimer: Timer?
    private var sigTermSource: DispatchSourceSignal?
    private var sigIntSource: DispatchSourceSignal?

    private var daemonState: DaemonStateModel?
    private var daemonRunning = false
    private var humaConfig: HumaConfigModel?
    private var updateCache: UpdateCheckModel?
    private var autostartInstalled = false
    private var recentSessions: [SessionSummaryModel] = []
    private var sessionsLoadedOnce = false
    private var sessionsRefreshing = false
    private var lastSessionsFetchAt: Date = .distantPast
    private var busyAction = false
    private var temporaryBanner: String?
    private var bannerClearWorkItem: DispatchWorkItem?

    init(config: AppConfig) {
        self.config = config
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        writePidFile()
        installSignalHandlers()

        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.menu = menu
        menu.delegate = self
        menu.autoenablesItems = false
        statusItem = item

        refreshLocalFiles()
        rebuildMenu()
        refreshSessionsInBackground(force: true)

        pollTimer = Timer.scheduledTimer(
            timeInterval: 2.0,
            target: self,
            selector: #selector(handlePollTimer(_:)),
            userInfo: nil,
            repeats: true
        )
    }

    func applicationWillTerminate(_ notification: Notification) {
        pollTimer?.invalidate()
        removePidFile()
    }

    func menuWillOpen(_ menu: NSMenu) {
        refreshLocalFiles()
        rebuildMenu()
        if Date().timeIntervalSince(lastSessionsFetchAt) > 15.0 {
            refreshSessionsInBackground(force: false)
        }
    }

    @objc private func handlePollTimer(_ timer: Timer) {
        refreshLocalFiles()
        updateStatusBarButton()
        if Date().timeIntervalSince(lastSessionsFetchAt) > 60.0 {
            refreshSessionsInBackground(force: false)
        }
    }

    private func writePidFile() {
        let dir = (config.pidFile as NSString).deletingLastPathComponent
        try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
        let pidStr = "\\(ProcessInfo.processInfo.processIdentifier)\\n"
        try? pidStr.write(toFile: config.pidFile, atomically: true, encoding: .utf8)
    }

    private func removePidFile() {
        let myPid = ProcessInfo.processInfo.processIdentifier
        if readPidFromFile(config.pidFile) == myPid {
            try? FileManager.default.removeItem(atPath: config.pidFile)
        }
    }

    private func installSignalHandlers() {
        signal(SIGTERM, SIG_IGN)
        signal(SIGINT, SIG_IGN)

        let termSrc = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        termSrc.setEventHandler { [weak self] in
            MainActor.assumeIsolated {
                self?.removePidFile()
                NSApplication.shared.terminate(nil)
            }
        }
        termSrc.resume()
        sigTermSource = termSrc

        let intSrc = DispatchSource.makeSignalSource(signal: SIGINT, queue: .main)
        intSrc.setEventHandler { [weak self] in
            MainActor.assumeIsolated {
                self?.removePidFile()
                NSApplication.shared.terminate(nil)
            }
        }
        intSrc.resume()
        sigIntSource = intSrc
    }

    private func currentL10n() -> L10n {
        L10n(locale: AppLocale.detect(configLanguage: humaConfig?.language))
    }

    private func refreshLocalFiles() {
        daemonState = decodeJsonFile(config.daemonStatePath, as: DaemonStateModel.self)
        humaConfig = decodeJsonFile(config.configPath, as: HumaConfigModel.self)
        updateCache = decodeJsonFile(config.updateCachePath, as: UpdateCheckModel.self)
        autostartInstalled = FileManager.default.fileExists(atPath: config.launchAgentDaemonPlistPath)

        if let pid = readPidFromFile(config.daemonPidPath) ?? daemonState?.pid {
            daemonRunning = isPidAlive(pid)
        } else {
            daemonRunning = false
        }
    }

    private func computeStatusVisuals(l10n: L10n) -> (symbol: String, headline: String) {
        let sessionsCount = daemonState?.trackedSessionsCount ?? recentSessions.count
        let phase = daemonState?.phase ?? "idle"
        let paused = daemonState?.paused ?? false
        let pendingUpload = daemonState?.pendingUpload ?? false
        let pendingCommits = daemonState?.pendingUploadCommits ?? 0

        if busyAction {
            return ("icloud.and.arrow.up", l10n.syncingNow)
        }

        if !daemonRunning {
            if let err = daemonState?.lastError, !err.isEmpty {
                return ("exclamationmark.triangle", l10n.errorStatus(err))
            }
            return ("pause.circle", l10n.daemonStopped)
        }

        if phase == "error", let err = daemonState?.lastError, !err.isEmpty {
            return ("exclamationmark.triangle", l10n.errorStatus(err))
        }

        if paused || phase == "paused" {
            return ("pause.circle", l10n.paused(sessionsCount))
        }

        if phase == "uploading" {
            return ("icloud.and.arrow.up", l10n.uploading)
        }

        if phase == "snapshotting" {
            return ("arrow.triangle.2.circlepath", l10n.snapshotting)
        }

        if phase == "watching" {
            return ("arrow.triangle.2.circlepath", l10n.watching)
        }

        if pendingUpload || pendingCommits > 0 {
            return ("icloud.and.arrow.up", l10n.waitingForIdle(pendingCommits))
        }

        return ("checkmark.icloud", l10n.synced(sessionsCount))
    }

    private func updateStatusBarButton() {
        guard let button = statusItem?.button else { return }
        let l10n = currentL10n()
        let visuals = computeStatusVisuals(l10n: l10n)

        if let image = NSImage(systemSymbolName: visuals.symbol, accessibilityDescription: "Huma") {
            image.isTemplate = true
            button.image = image
            button.title = ""
        } else {
            button.image = nil
            button.title = "Huma"
        }

        let tipSuffix = temporaryBanner ?? visuals.headline
        button.toolTip = "Huma — \\(tipSuffix)"
    }

    private func showTemporaryBanner(_ text: String) {
        bannerClearWorkItem?.cancel()
        temporaryBanner = text
        updateStatusBarButton()
        rebuildMenu()

        let work = DispatchWorkItem { [weak self] in
            MainActor.assumeIsolated {
                self?.temporaryBanner = nil
                self?.updateStatusBarButton()
                self?.rebuildMenu()
            }
        }
        bannerClearWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 4.0, execute: work)
    }

    private func rebuildMenu() {
        let l10n = currentL10n()
        let visuals = computeStatusVisuals(l10n: l10n)
        updateStatusBarButton()

        menu.removeAllItems()

        // 1. Live Status Header
        let statusLine = NSMenuItem(title: visuals.headline, action: nil, keyEquivalent: "")
        statusLine.isEnabled = false
        menu.addItem(statusLine)

        let remoteName = daemonState?.remoteName ?? humaConfig?.defaultRemote
        let remoteUrl = remoteName.flatMap { humaConfig?.remotes?[$0]?.url }
        var subText = l10n.remoteSummary(remoteName, url: remoteUrl)
        if let rel = l10n.relativeTime(daemonState?.lastUploadAt ?? daemonState?.lastTickAt) {
            subText += " · " + l10n.lastSyncSuffix(rel)
        }
        let remoteLine = NSMenuItem(title: subText, action: nil, keyEquivalent: "")
        remoteLine.isEnabled = false
        menu.addItem(remoteLine)

        if let banner = temporaryBanner {
            let bannerItem = NSMenuItem(title: banner, action: nil, keyEquivalent: "")
            bannerItem.isEnabled = false
            menu.addItem(bannerItem)
        }

        menu.addItem(NSMenuItem.separator())

        // 2. Sync & Upload Now
        let syncItem = NSMenuItem(
            title: busyAction ? l10n.syncingNow : l10n.syncNow,
            action: #selector(handleSyncNow),
            keyEquivalent: "s"
        )
        syncItem.target = self
        syncItem.isEnabled = !busyAction
        menu.addItem(syncItem)

        // 3. Pause / Resume Auto-Sync
        let isPaused = daemonState?.paused ?? false
        let pauseItem = NSMenuItem(
            title: isPaused ? l10n.resumeAutoSync : l10n.pauseAutoSync,
            action: #selector(handleTogglePause),
            keyEquivalent: "p"
        )
        pauseItem.target = self
        pauseItem.isEnabled = !busyAction
        menu.addItem(pauseItem)

        menu.addItem(NSMenuItem.separator())

        // 4. Recent Sessions Submenu
        let sessionsMenuItem = NSMenuItem(title: l10n.recentSessions, action: nil, keyEquivalent: "")
        let sessionsSubmenu = NSMenu()
        sessionsSubmenu.autoenablesItems = false

        if recentSessions.isEmpty {
            let emptyItem = NSMenuItem(
                title: sessionsRefreshing && !sessionsLoadedOnce ? l10n.loadingSessions : l10n.noSessions,
                action: nil,
                keyEquivalent: ""
            )
            emptyItem.isEnabled = false
            sessionsSubmenu.addItem(emptyItem)
        } else {
            for session in recentSessions.prefix(12) {
                let rawTitle = stripControlCharacters(session.meta.title).trimmingCharacters(in: .whitespacesAndNewlines)
                let clipped = rawTitle.count > 38 ? String(rawTitle.prefix(38)) + "…" : rawTitle
                let turnsSuffix = session.turnCount.map { " · \\($0)t" } ?? ""
                let label = "\\(clipped) [\\(session.meta.sourceHarness)]\\(turnsSuffix)"

                guard let checkoutCmd = buildSafeCheckoutCommand(
                    slug: session.meta.slug,
                    sourceHarness: session.meta.sourceHarness
                ) else {
                    continue
                }

                let sItem = NSMenuItem(
                    title: label,
                    action: #selector(handleCopySessionCheckout(_:)),
                    keyEquivalent: ""
                )
                sItem.target = self
                sItem.representedObject = checkoutCmd
                sItem.toolTip = checkoutCmd
                sessionsSubmenu.addItem(sItem)
            }
        }

        sessionsSubmenu.addItem(NSMenuItem.separator())
        let refreshItem = NSMenuItem(
            title: l10n.refreshSessions,
            action: #selector(handleRefreshSessions),
            keyEquivalent: ""
        )
        refreshItem.target = self
        sessionsSubmenu.addItem(refreshItem)

        sessionsMenuItem.submenu = sessionsSubmenu
        menu.addItem(sessionsMenuItem)

        // 5. Update Available / Check for Updates
        if let latest = updateCache?.latestVersion,
           isVersionNewer(latest, than: config.currentVersion) {
            let updItem = NSMenuItem(
                title: l10n.updateAvailable(updateCache?.tagName ?? latest),
                action: #selector(handleRunUpdate),
                keyEquivalent: "u"
            )
            updItem.target = self
            menu.addItem(updItem)
        } else {
            let checkItem = NSMenuItem(
                title: l10n.checkForUpdates,
                action: #selector(handleCheckForUpdates),
                keyEquivalent: ""
            )
            checkItem.target = self
            menu.addItem(checkItem)
        }

        menu.addItem(NSMenuItem.separator())

        // 6. Start at Login toggle
        let loginItem = NSMenuItem(
            title: l10n.startAtLogin,
            action: #selector(handleToggleAutostart),
            keyEquivalent: ""
        )
        loginItem.target = self
        loginItem.state = autostartInstalled ? .on : .off
        menu.addItem(loginItem)

        // 7. Open Daemon Log
        let logItem = NSMenuItem(
            title: l10n.openDaemonLog,
            action: #selector(handleOpenLog),
            keyEquivalent: "l"
        )
        logItem.target = self
        menu.addItem(logItem)

        // 8. Start / Stop Daemon
        let daemonActionItem = NSMenuItem(
            title: daemonRunning ? l10n.stopDaemon : l10n.startDaemon,
            action: #selector(handleToggleDaemon),
            keyEquivalent: ""
        )
        daemonActionItem.target = self
        daemonActionItem.isEnabled = !busyAction
        menu.addItem(daemonActionItem)

        menu.addItem(NSMenuItem.separator())

        // 9. Quit Huma Bar
        let quitItem = NSMenuItem(
            title: l10n.quitBar,
            action: #selector(handleQuit),
            keyEquivalent: "q"
        )
        quitItem.target = self
        menu.addItem(quitItem)
    }

    // MARK: - Subprocess Actions

    private func runHumaAction(
        _ subArgs: [String],
        markBusy: Bool = true,
        onDone: (@MainActor @Sendable () -> Void)? = nil
    ) {
        if markBusy {
            busyAction = true
            rebuildMenu()
        }
        let args = config.humaArguments(subArgs)
        let env = config.subprocessEnvironment()
        let bin = config.humaBin

        runProcessInBackground(executablePath: bin, arguments: args, environment: env) { [weak self] _, _, _ in
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let self = self else { return }
                    if markBusy {
                        self.busyAction = false
                    }
                    self.refreshLocalFiles()
                    self.rebuildMenu()
                    onDone?()
                }
            }
        }
    }

    private func refreshSessionsInBackground(force: Bool) {
        if sessionsRefreshing && !force { return }
        sessionsRefreshing = true
        lastSessionsFetchAt = Date()

        let args = config.humaArguments(["list", "--all", "--json"])
        let env = config.subprocessEnvironment()
        let bin = config.humaBin

        runProcessInBackground(executablePath: bin, arguments: args, environment: env) { [weak self] code, stdout, _ in
            var parsedSessions: [SessionSummaryModel]? = nil
            if code == 0, let data = stdout.data(using: .utf8),
               let decoded = try? JSONDecoder().decode(ListSessionsOutputModel.self, from: data),
               let list = decoded.sessions {
                parsedSessions = list.sorted { $0.meta.updatedAt > $1.meta.updatedAt }
            }
            let finalSessions = parsedSessions

            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let self = self else { return }
                    self.sessionsRefreshing = false
                    self.sessionsLoadedOnce = true
                    if let list = finalSessions {
                        self.recentSessions = list
                    }
                    self.rebuildMenu()
                }
            }
        }
    }

    @objc private func handleSyncNow() {
        runHumaAction(["daemon", "sync-now", "--json"]) { [weak self] in
            self?.refreshSessionsInBackground(force: true)
        }
    }

    @objc private func handleTogglePause() {
        let isPaused = daemonState?.paused ?? false
        runHumaAction(["daemon", isPaused ? "resume" : "pause", "--json"])
    }

    @objc private func handleCopySessionCheckout(_ sender: NSMenuItem) {
        guard let cmd = sender.representedObject as? String else { return }
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(cmd, forType: .string)
        let l10n = currentL10n()
        showTemporaryBanner(l10n.copiedNotice(cmd))
    }

    @objc private func handleRefreshSessions() {
        refreshSessionsInBackground(force: true)
    }

    @objc private func handleCheckForUpdates() {
        runHumaAction(["update", "--check", "--json"], markBusy: false)
    }

    @objc private func handleRunUpdate() {
        let safeUrl = safeHttpsReleaseUrl(updateCache?.releaseUrl)
        var rawParts: [String] = [config.humaBin]
        rawParts.append(contentsOf: config.humaArguments(["update"]))

        // Refuse AppleScript Terminal invocation if any path/arg contains control chars (e.g. CR/LF)
        let hasControlChars = rawParts.contains { part in
            part.unicodeScalars.contains { $0.value < 0x20 || $0.value == 0x7F }
        }
        if hasControlChars {
            if let url = safeUrl {
                NSWorkspace.shared.open(url)
            } else {
                runHumaAction(["update"])
            }
            return
        }

        let shellCmd = rawParts.map { shellSingleQuote($0) }.joined(separator: " ")
        let escapedCmd = appleScriptStringEscape(shellCmd)
        let script = "tell application \\"Terminal\\"\\nactivate\\ndo script \\"\\(escapedCmd)\\"\\nend tell"

        runProcessInBackground(
            executablePath: "/usr/bin/osascript",
            arguments: ["-e", script],
            environment: config.subprocessEnvironment()
        ) { [weak self] code, _, _ in
            if code != 0 {
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        if let url = safeUrl {
                            NSWorkspace.shared.open(url)
                        } else {
                            self?.runHumaAction(["update"])
                        }
                    }
                }
            }
        }
    }

    @objc private func handleToggleAutostart() {
        if autostartInstalled {
            runHumaAction(["daemon", "autostart", "uninstall", "--json"])
        } else {
            runHumaAction(["daemon", "autostart", "install", "--menubar", "--json"])
        }
    }

    @objc private func handleOpenLog() {
        let fm = FileManager.default
        let logPath = config.daemonLogPath
        if !fm.fileExists(atPath: logPath) {
            let dir = (logPath as NSString).deletingLastPathComponent
            try? fm.createDirectory(atPath: dir, withIntermediateDirectories: true)
            fm.createFile(atPath: logPath, contents: Data(), attributes: nil)
        }
        NSWorkspace.shared.open(URL(fileURLWithPath: logPath))
    }

    @objc private func handleToggleDaemon() {
        if daemonRunning {
            runHumaAction(["daemon", "stop", "--json"])
        } else {
            runHumaAction(["daemon", "start", "--json"])
        }
    }

    @objc private func handleQuit() {
        NSApplication.shared.terminate(nil)
    }
}

// MARK: - Entrypoint

MainActor.assumeIsolated {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let controller = HumaMenuBarController(config: AppConfig.parse())
    app.delegate = controller
    withExtendedLifetime(controller) {
        app.run()
    }
}
`;

export function getMenubarSourceHash(): string {
  return sha256Hex(MENUBAR_SWIFT_SOURCE).slice(0, 12);
}

export function getCachedMenubarBinaryPath(paths: HumaPaths): string {
  return join(paths.binDir, `huma-menubar-${getMenubarSourceHash()}`);
}

export function resolveSwiftcPath(override?: string): string | null {
  if (override !== undefined) {
    return override.length > 0 && existsSync(override) ? override : null;
  }
  if (existsSync("/usr/bin/swiftc")) {
    return "/usr/bin/swiftc";
  }
  return Bun.which("swiftc");
}

function isRegularCachedBinary(binaryPath: string): boolean {
  try {
    const st = lstatSync(binaryPath);
    return !st.isSymbolicLink() && st.isFile() && (st.mode & 0o111) !== 0;
  } catch {
    return false;
  }
}

function ensureSafeBinDir(binDir: string): void {
  try {
    const st = lstatSync(binDir);
    if (st.isSymbolicLink() || !st.isDirectory()) {
      throw new Error(
        `Refusing to write Menu Bar binary: "${binDir}" is not a regular directory (symlink or non-directory detected).`,
      );
    }
  } catch (err: unknown) {
    const code = (err as NodeJS.ErrnoException | null)?.code;
    if (code === "ENOENT") {
      mkdirSync(binDir, { recursive: true, mode: 0o755 });
      return;
    }
    throw err;
  }
}

function pruneStaleMenubarBinaries(binDir: string, keepBasename: string): void {
  if (!existsSync(binDir)) return;
  try {
    for (const entry of readdirSync(binDir)) {
      if (entry.startsWith("huma-menubar-") && entry !== keepBasename) {
        rmSync(join(binDir, entry), { force: true });
      }
    }
  } catch {
    // non-fatal cleanup
  }
}

export function compileMenubarBinary(options: MenubarCompileOptions): MenubarCompileResult {
  const platform = options.platform ?? process.platform;
  if (platform !== "darwin") {
    throw new Error(
      `The native Menu Bar companion ("huma bar") is only available on macOS (current platform: ${platform}). You can still run the background daemon with "huma daemon start".`,
    );
  }

  const swiftcPath = resolveSwiftcPath(options.swiftcBin);
  if (!swiftcPath) {
    throw new Error(
      'macOS Swift compiler ("swiftc") was not found. Install Xcode Command Line Tools with `xcode-select --install` to enable `huma bar`.',
    );
  }

  ensureSafeBinDir(options.paths.binDir);

  const sourceHash = getMenubarSourceHash();
  const binaryPath = getCachedMenubarBinaryPath(options.paths);

  if (!options.force && isRegularCachedBinary(binaryPath)) {
    return {
      binaryPath,
      sourceHash,
      cached: true,
      swiftcPath,
    };
  }

  const buildDir = mkdtempSync(join(tmpdir(), "huma-menubar-build-"));
  const swiftFile = join(buildDir, "main.swift");
  const builtBinary = join(buildDir, "huma-menubar");
  const nonce = randomBytes(8).toString("hex");
  const stagedBinary = join(
    options.paths.binDir,
    `.huma-menubar-${sourceHash}.tmp.${process.pid}.${nonce}`,
  );
  let stagedCreated = false;

  try {
    writeFileSync(swiftFile, MENUBAR_SWIFT_SOURCE, "utf-8");

    const proc = Bun.spawnSync(
      [swiftcPath, "-O", "-framework", "AppKit", swiftFile, "-o", builtBinary],
      {
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      },
    );

    if (proc.exitCode !== 0) {
      const detail = (proc.stderr.toString() || proc.stdout.toString()).trim();
      throw new Error(
        `Failed to compile native macOS Menu Bar companion via ${swiftcPath} (exit ${proc.exitCode})${detail ? `:\n${detail}` : "."}`,
      );
    }

    const compiledBytes = readFileSync(builtBinary);
    writeFileSync(stagedBinary, compiledBytes, { flag: "wx", mode: 0o755 });
    stagedCreated = true;
    chmodSync(stagedBinary, 0o755);

    // Atomic rename onto binaryPath replaces any stale file or symlink without following symlink target
    renameSync(stagedBinary, binaryPath);
    stagedCreated = false;
    pruneStaleMenubarBinaries(options.paths.binDir, `huma-menubar-${sourceHash}`);

    return {
      binaryPath,
      sourceHash,
      cached: false,
      swiftcPath,
    };
  } finally {
    if (stagedCreated) {
      rmSync(stagedBinary, { force: true });
    }
    rmSync(buildDir, { recursive: true, force: true });
  }
}

export function getMenubarStatus(
  paths: HumaPaths,
  platform: NodeJS.Platform = process.platform,
): MenubarStatusReport {
  const sourceHash = getMenubarSourceHash();
  const binaryPath = getCachedMenubarBinaryPath(paths);
  const binaryCached = isRegularCachedBinary(binaryPath);
  const supported = platform === "darwin";
  const pid = readPidFile(paths.menubarPidPath);
  let stalePidCleaned = false;

  if (pid !== null && isProcessAlive(pid)) {
    return {
      running: true,
      stalePidCleaned: false,
      pid,
      supported,
      binaryPath,
      binaryCached,
      sourceHash,
      logPath: paths.menubarLogPath,
    };
  }

  if (pid !== null) {
    clearPidFile(paths.menubarPidPath);
    stalePidCleaned = true;
  }

  return {
    running: false,
    stalePidCleaned,
    pid: null,
    supported,
    binaryPath,
    binaryCached,
    sourceHash,
    logPath: paths.menubarLogPath,
  };
}

function buildMenubarArgs(
  paths: HumaPaths,
  invocation: HumaInvocation,
  harnessHome?: string,
): string[] {
  return [
    "--home",
    paths.home,
    "--huma-bin",
    invocation.executablePath,
    ...(invocation.scriptPath ? ["--huma-script", invocation.scriptPath] : []),
    ...(harnessHome ? ["--harness-home", harnessHome] : []),
    "--version",
    CURRENT_VERSION,
    "--pid-file",
    paths.menubarPidPath,
  ];
}

export async function startDetachedMenubar(
  repo: HumaRepository,
  options: StartMenubarOptions,
): Promise<StartMenubarResult> {
  const paths = repo.paths;
  let daemonReport: DaemonStatusReport | null = null;

  if (options.withDaemon !== false) {
    repo.ensureInitialized();
    daemonReport = await startDetachedDaemon(repo, {
      humaHome: options.humaHome,
      harnessHome: options.harnessHome,
      intervalMs: options.intervalMs ?? 30_000,
      idleSeconds: options.idleSeconds,
      remoteName: options.remoteName,
      autoPush: options.autoPush !== false,
      entryScript: options.entryScript,
    });
  }

  const existing = getMenubarStatus(paths, options.platform);
  if (existing.running && !options.forceRebuild) {
    return {
      menubar: existing,
      daemon: daemonReport,
      compiled: false,
    };
  }

  if (existing.running && options.forceRebuild) {
    await stopMenubarProcess(paths);
  }

  const compiled = compileMenubarBinary({
    paths,
    force: options.forceRebuild,
    platform: options.platform,
    swiftcBin: options.swiftcBin,
  });

  const invocation = resolveHumaInvocation({ entryScript: options.entryScript });
  const args = buildMenubarArgs(paths, invocation, options.harnessHome);

  mkdirSync(dirname(paths.menubarLogPath), { recursive: true });
  const logFd = openSync(paths.menubarLogPath, "a");

  const child = Bun.spawn([compiled.binaryPath, ...args], {
    stdin: "ignore",
    stdout: logFd,
    stderr: logFd,
    detached: true,
    env: {
      ...process.env,
      HUMA_HOME: paths.home,
      HUMA_BIN: invocation.executablePath,
      ...(invocation.scriptPath ? { HUMA_SCRIPT: invocation.scriptPath } : {}),
      ...(options.harnessHome ? { HUMA_HARNESS_HOME: options.harnessHome } : {}),
      HUMA_VERSION: CURRENT_VERSION,
    },
  });
  child.unref();
  closeSync(logFd);

  const deadline = Date.now() + 3000;
  while (Date.now() < deadline) {
    const status = getMenubarStatus(paths, options.platform);
    if (status.running) {
      return {
        menubar: status,
        daemon: daemonReport,
        compiled: !compiled.cached,
      };
    }
    await Bun.sleep(60);
  }

  return {
    menubar: getMenubarStatus(paths, options.platform),
    daemon: daemonReport,
    compiled: !compiled.cached,
  };
}

export async function runMenubarForeground(
  paths: HumaPaths,
  options?: {
    harnessHome?: string;
    entryScript?: string;
    forceRebuild?: boolean;
    platform?: NodeJS.Platform;
    swiftcBin?: string;
  },
): Promise<number> {
  const compiled = compileMenubarBinary({
    paths,
    force: options?.forceRebuild,
    platform: options?.platform,
    swiftcBin: options?.swiftcBin,
  });

  const invocation = resolveHumaInvocation({ entryScript: options?.entryScript });
  const args = buildMenubarArgs(paths, invocation, options?.harnessHome);

  const child = Bun.spawn([compiled.binaryPath, ...args], {
    stdin: "ignore",
    stdout: "inherit",
    stderr: "inherit",
    env: {
      ...process.env,
      HUMA_HOME: paths.home,
      HUMA_BIN: invocation.executablePath,
      ...(invocation.scriptPath ? { HUMA_SCRIPT: invocation.scriptPath } : {}),
      ...(options?.harnessHome ? { HUMA_HARNESS_HOME: options.harnessHome } : {}),
      HUMA_VERSION: CURRENT_VERSION,
    },
  });

  const forwardTerm = () => {
    try {
      child.kill("SIGTERM");
    } catch {
      // ignore
    }
  };
  process.once("SIGTERM", forwardTerm);
  process.once("SIGINT", forwardTerm);

  const exitCode = await child.exited;
  process.off("SIGTERM", forwardTerm);
  process.off("SIGINT", forwardTerm);
  return exitCode;
}

export async function stopMenubarProcess(
  paths: HumaPaths,
  options?: { timeoutMs?: number; withDaemon?: boolean },
): Promise<StopMenubarResult> {
  const timeoutMs = options?.timeoutMs ?? 5000;
  const status = getMenubarStatus(paths);
  let wasRunning = false;
  let targetPid: number | null = null;

  const clearIfOwned = (pid: number) => {
    if (readPidFile(paths.menubarPidPath) === pid) {
      clearPidFile(paths.menubarPidPath);
    }
  };

  if (status.running && status.pid !== null) {
    wasRunning = true;
    targetPid = status.pid;
    try {
      process.kill(targetPid, "SIGTERM");
    } catch {
      clearIfOwned(targetPid);
      wasRunning = false;
    }

    if (wasRunning) {
      const deadline = Date.now() + timeoutMs;
      while (Date.now() < deadline) {
        if (!isProcessAlive(targetPid)) {
          clearIfOwned(targetPid);
          break;
        }
        await Bun.sleep(50);
      }

      if (isProcessAlive(targetPid)) {
        try {
          process.kill(targetPid, "SIGKILL");
        } catch {
          // ignore
        }
        clearIfOwned(targetPid);
      }
    }
  }

  let daemonStopped: boolean | undefined;
  if (options?.withDaemon) {
    const res = await stopDaemonProcess(paths, timeoutMs);
    daemonStopped = res.wasRunning && res.stopped;
  }

  return {
    stopped: true,
    wasRunning,
    pid: targetPid,
    ...(daemonStopped !== undefined ? { daemonStopped } : {}),
  };
}
