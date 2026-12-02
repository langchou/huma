import AppKit
import CoreGraphics
import Darwin
import Foundation

// MARK: - Configuration

struct AppConfig: Sendable {
    static let bundleIdentifier = "dev.huma.menubar"
    static let daemonUserStoppedDefaultsKey = "huma.daemonUserStopped"

    let humaHome: String
    let explicitHumaBin: String?
    let humaScript: String?
    let harnessHome: String?
    let currentVersion: String
    let bundledCliPath: String?
    let appExecutablePath: String
    let noAutoDaemon: Bool

    var daemonStatePath: String { (humaHome as NSString).appendingPathComponent("daemon-state.json") }
    var daemonControlPath: String { (humaHome as NSString).appendingPathComponent("daemon-control.json") }
    var daemonPidPath: String { (humaHome as NSString).appendingPathComponent("daemon.pid") }
    var daemonLogPath: String { (humaHome as NSString).appendingPathComponent("daemon.log") }
    var appLogPath: String { (humaHome as NSString).appendingPathComponent("huma-app.log") }
    var configPath: String { (humaHome as NSString).appendingPathComponent("config.json") }
    var updateCachePath: String { (humaHome as NSString).appendingPathComponent("update-check.json") }

    var homeDir: String { FileManager.default.homeDirectoryForCurrentUser.path }
    var localBinDir: String { (homeDir as NSString).appendingPathComponent(".local/bin") }
    var localCliPath: String { (localBinDir as NSString).appendingPathComponent("huma") }

    var launchAgentMenubarPlistPath: String {
        (homeDir as NSString).appendingPathComponent("Library/LaunchAgents/\(AppConfig.bundleIdentifier).plist")
    }

    var isCustomHome: Bool {
        let defaultHome = (homeDir as NSString).appendingPathComponent(".huma")
        return URL(fileURLWithPath: humaHome).standardizedFileURL.path != URL(fileURLWithPath: defaultHome).standardizedFileURL.path
    }

    func resolvedHumaBin() -> String {
        return resolveHumaBinPath(
            explicitBin: explicitHumaBin,
            homeDir: homeDir,
            bundledPath: bundledCliPath
        )
    }

    func isUsingBundledCli() -> Bool {
        guard let bundled = bundledCliPath, !bundled.isEmpty else { return false }
        let resolved = URL(fileURLWithPath: resolvedHumaBin()).resolvingSymlinksInPath().path
        let bundledReal = URL(fileURLWithPath: bundled).resolvingSymlinksInPath().path
        return resolved == bundledReal
    }

    func hasBundledCli() -> Bool {
        guard let bundled = bundledCliPath, !bundled.isEmpty else { return false }
        return FileManager.default.isExecutableFile(atPath: bundled)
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

    func subprocessEnvironment(forBin binPath: String? = nil) -> [String: String] {
        var env = ProcessInfo.processInfo.environment
        env["HUMA_HOME"] = humaHome
        env["NO_COLOR"] = "1"
        if let hh = harnessHome, !hh.isEmpty {
            env["HUMA_HARNESS_HOME"] = hh
        }
        let chosenBin = binPath ?? resolvedHumaBin()
        let binDir = (chosenBin as NSString).deletingLastPathComponent
        let preferredDirs = [
            binDir,
            localBinDir,
            (homeDir as NSString).appendingPathComponent(".bun/bin"),
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
        ]
        var seen = Set<String>()
        var merged: [String] = []
        for dir in preferredDirs where !dir.isEmpty && !seen.contains(dir) {
            seen.insert(dir)
            merged.append(dir)
        }
        if let existing = env["PATH"], !existing.isEmpty {
            for part in existing.split(separator: ":") {
                let s = String(part)
                if !s.isEmpty && !seen.contains(s) {
                    seen.insert(s)
                    merged.append(s)
                }
            }
        }
        env["PATH"] = merged.joined(separator: ":")
        return env
    }

    static func parse() -> AppConfig {
        let env = ProcessInfo.processInfo.environment
        let args = CommandLine.arguments

        func flagValue(_ name: String) -> String? {
            guard let idx = args.firstIndex(of: name), idx + 1 < args.count else { return nil }
            return args[idx + 1]
        }

        let homeDir = FileManager.default.homeDirectoryForCurrentUser.path
        let defaultHome = (homeDir as NSString).appendingPathComponent(".huma")
        let home = flagValue("--home") ?? env["HUMA_HOME"] ?? defaultHome

        let rawExplicitBin = flagValue("--huma-bin") ?? env["HUMA_BIN"]
        let explicitBin = (rawExplicitBin?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false)
            ? rawExplicitBin?.trimmingCharacters(in: .whitespacesAndNewlines)
            : nil

        let script = flagValue("--huma-script") ?? env["HUMA_SCRIPT"]
        let harnessHome = flagValue("--harness-home") ?? env["HUMA_HARNESS_HOME"]

        let bundleVersion = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        let version = flagValue("--version") ?? env["HUMA_VERSION"] ?? bundleVersion ?? "0.0.0"

        let bundledCliPath = Bundle.main.resourceURL?
            .appendingPathComponent("bin/huma")
            .path

        let executablePath = Bundle.main.executablePath
            ?? args.first
            ?? "/Applications/Huma.app/Contents/MacOS/Huma"

        let noAutoDaemon = args.contains("--no-auto-daemon")
            || env["HUMA_APP_NO_AUTO_DAEMON"] == "1"

        return AppConfig(
            humaHome: home,
            explicitHumaBin: explicitBin,
            humaScript: (script?.isEmpty == false) ? script : nil,
            harnessHome: (harnessHome?.isEmpty == false) ? harnessHome : nil,
            currentVersion: version,
            bundledCliPath: bundledCliPath,
            appExecutablePath: executablePath,
            noAutoDaemon: noAutoDaemon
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

struct DaemonControlModel: Decodable, Sendable {
    let paused: Bool?
    let syncNowRequestedAt: String?
    let syncNowNonce: String?
    let updatedAt: String?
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
        isZh ? "已同步 · \(count) 个会话" : "Synced · \(count) \(count == 1 ? "session" : "sessions")"
    }

    func waitingForIdle(_ commits: Int) -> String {
        if isZh {
            return commits > 0 ? "等待空闲后上传（\(commits) 个提交）…" : "等待空闲后上传…"
        }
        return commits > 0
            ? "Waiting for idle to upload (\(commits) \(commits == 1 ? "commit" : "commits"))…"
            : "Waiting for idle to upload…"
    }

    var uploading: String { isZh ? "正在上传同步…" : "Uploading…" }
    var snapshotting: String { isZh ? "正在采集本地快照…" : "Snapshotting sessions…" }
    var watching: String { isZh ? "监听会话变化中…" : "Watching session activity…" }

    func paused(_ count: Int) -> String {
        isZh ? "已暂停 · \(count) 个会话" : "Paused · \(count) \(count == 1 ? "session" : "sessions")"
    }

    var daemonStopped: String { isZh ? "后台守护进程未运行" : "Daemon Stopped" }

    func errorStatus(_ msg: String) -> String {
        let trimmed = msg.count > 42 ? String(msg.prefix(42)) + "…" : msg
        return isZh ? "同步异常：\(trimmed)" : "Error: \(trimmed)"
    }

    func remoteSummary(_ name: String?, url: String?) -> String {
        guard let name = name, !name.isEmpty else {
            return isZh ? "远端：未配置（仅本地快照）" : "Remote: none (local snapshots only)"
        }
        if let url = url, !url.isEmpty {
            let shortUrl = url.count > 36 ? String(url.prefix(36)) + "…" : url
            return isZh ? "远端：\(name) · \(shortUrl)" : "Remote: \(name) · \(shortUrl)"
        }
        return isZh ? "远端：\(name)" : "Remote: \(name)"
    }

    func lastSyncSuffix(_ relative: String) -> String {
        isZh ? "上次上传：\(relative)" : "Last upload: \(relative)"
    }

    func copiedNotice(_ cmd: String) -> String {
        isZh ? "已复制：\(cmd)" : "Copied: \(cmd)"
    }

    var connectCloudStorage: String {
        isZh ? "连接云存储 (Cloudflare R2)..." : "Connect Cloud Storage (Cloudflare R2)…"
    }

    var openingCloudSetup: String {
        isZh ? "正在打开终端配置 Cloudflare R2…" : "Opening Terminal for Cloudflare R2 setup…"
    }

    var installCli: String {
        isZh ? "安装命令行工具 (huma)" : "Install CLI (huma) to ~/.local/bin"
    }

    func updateCli(_ version: String) -> String {
        let display = version.hasPrefix("v") ? version : "v\(version)"
        return isZh ? "更新命令行工具 (huma) 至 \(display)" : "Update CLI (huma) in ~/.local/bin (\(display))"
    }

    var cliInstalledNotice: String {
        isZh ? "已安装命令行工具：~/.local/bin/huma" : "Installed CLI to ~/.local/bin/huma"
    }

    func cliInstallFailed(_ msg: String) -> String {
        let trimmed = msg.count > 48 ? String(msg.prefix(48)) + "…" : msg
        return isZh ? "安装命令行工具失败：\(trimmed)" : "CLI install failed: \(trimmed)"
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
        let display = ver.hasPrefix("v") ? ver : "v\(ver)"
        return isZh ? "发现新版本：\(display)" : "Update Available: \(display)"
    }

    var checkForUpdates: String { isZh ? "检查更新…" : "Check for Updates…" }
    var launchAtLogin: String { isZh ? "开机自启动" : "Launch at Login" }
    var launchAtLoginEnabled: String { isZh ? "已开启开机自启动" : "Launch at Login enabled" }
    var launchAtLoginDisabled: String { isZh ? "已关闭开机自启动" : "Launch at Login disabled" }
    func launchAtLoginFailed(_ msg: String) -> String {
        let trimmed = msg.count > 44 ? String(msg.prefix(44)) + "…" : msg
        return isZh ? "开机自启动设置失败：\(trimmed)" : "Launch at Login failed: \(trimmed)"
    }

    var openDaemonLog: String { isZh ? "查看后台日志" : "Open Daemon Log" }
    var startDaemon: String { isZh ? "启动后台进程" : "Start Daemon" }
    var stopDaemon: String { isZh ? "停止后台进程" : "Stop Daemon" }
    var quitApp: String { isZh ? "退出 Huma" : "Quit Huma" }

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
        if delta < 60 { return isZh ? "\(delta) 秒前" : "\(delta)s ago" }
        if delta < 3600 {
            let mins = delta / 60
            return isZh ? "\(mins) 分钟前" : "\(mins)m ago"
        }
        if delta < 86400 {
            let hours = delta / 3600
            return isZh ? "\(hours) 小时前" : "\(hours)h ago"
        }
        let days = delta / 86400
        return isZh ? "\(days) 天前" : "\(days)d ago"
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

func parseVersionOutput(_ output: String) -> String? {
    let trimmed = output.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return nil }
    for token in trimmed.split(whereSeparator: { $0.isWhitespace }) {
        let candidate = String(token)
        if parseSemverTuple(candidate) != nil {
            return candidate.hasPrefix("v") || candidate.hasPrefix("V")
                ? String(candidate.dropFirst())
                : candidate
        }
    }
    return nil
}

func isVersionNewer(_ candidate: String, than current: String) -> Bool {
    guard let c = parseSemverTuple(candidate), let cur = parseSemverTuple(current) else {
        return false
    }
    if c.0 != cur.0 { return c.0 > cur.0 }
    if c.1 != cur.1 { return c.1 > cur.1 }
    return c.2 > cur.2
}

func resolveHumaBinPath(
    explicitBin: String?,
    homeDir: String,
    bundledPath: String?,
    isExecutable: (String) -> Bool = { FileManager.default.isExecutableFile(atPath: $0) }
) -> String {
    if let explicit = explicitBin?.trimmingCharacters(in: .whitespacesAndNewlines), !explicit.isEmpty {
        return explicit
    }

    let candidates = [
        (homeDir as NSString).appendingPathComponent(".local/bin/huma"),
        "/usr/local/bin/huma",
        "/opt/homebrew/bin/huma",
    ]
    for candidate in candidates where isExecutable(candidate) {
        return candidate
    }

    if let bundled = bundledPath?.trimmingCharacters(in: .whitespacesAndNewlines),
       !bundled.isEmpty,
       isExecutable(bundled) {
        return bundled
    }

    if let bundled = bundledPath?.trimmingCharacters(in: .whitespacesAndNewlines), !bundled.isEmpty {
        return bundled
    }
    return "/usr/local/bin/huma"
}

func stripControlCharacters(_ str: String) -> String {
    return String(str.unicodeScalars.filter { scalar in
        scalar.value >= 0x20 && scalar.value != 0x7F
    })
}

func shellSingleQuote(_ str: String) -> String {
    return "'" + str.replacingOccurrences(of: "'", with: "'\\''") + "'"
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
            ? "huma checkout \(cleaned) --mode native"
            : "huma checkout \(cleaned)"
    }
    let quoted = shellSingleQuote(cleaned)
    if cleaned.hasPrefix("-") {
        return isAntigravity
            ? "huma checkout --mode native -- \(quoted)"
            : "huma checkout -- \(quoted)"
    }
    return isAntigravity
        ? "huma checkout \(quoted) --mode native"
        : "huma checkout \(quoted)"
}

func appleScriptStringEscape(_ str: String) -> String {
    return stripControlCharacters(str)
        .replacingOccurrences(of: "\\", with: "\\\\")
        .replacingOccurrences(of: "\"", with: "\\\"")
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

func xmlEscape(_ str: String) -> String {
    return str
        .replacingOccurrences(of: "&", with: "&amp;")
        .replacingOccurrences(of: "<", with: "&lt;")
        .replacingOccurrences(of: ">", with: "&gt;")
        .replacingOccurrences(of: "\"", with: "&quot;")
        .replacingOccurrences(of: "'", with: "&apos;")
}

func buildStandaloneLaunchAgentPlistXml(
    label: String,
    executablePath: String,
    extraArguments: [String],
    environmentVariables: [String: String],
    logPath: String
) -> String {
    var lines: [String] = [
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">",
        "<plist version=\"1.0\">",
        "<dict>",
        "  <key>Label</key>",
        "  <string>\(xmlEscape(label))</string>",
        "  <key>ProgramArguments</key>",
        "  <array>",
        "    <string>\(xmlEscape(executablePath))</string>",
    ]
    for arg in extraArguments {
        lines.append("    <string>\(xmlEscape(arg))</string>")
    }
    lines.append(contentsOf: [
        "  </array>",
        "  <key>RunAtLoad</key>",
        "  <true/>",
        "  <key>KeepAlive</key>",
        "  <dict>",
        "    <key>SuccessfulExit</key>",
        "    <false/>",
        "  </dict>",
        "  <key>ThrottleInterval</key>",
        "  <integer>10</integer>",
        "  <key>ProcessType</key>",
        "  <string>Interactive</string>",
        "  <key>LimitLoadToSessionType</key>",
        "  <string>Aqua</string>",
    ])

    let sortedEnvKeys = environmentVariables.keys.sorted()
    if !sortedEnvKeys.isEmpty {
        lines.append("  <key>EnvironmentVariables</key>")
        lines.append("  <dict>")
        for key in sortedEnvKeys {
            if let value = environmentVariables[key] {
                lines.append("    <key>\(xmlEscape(key))</key>")
                lines.append("    <string>\(xmlEscape(value))</string>")
            }
        }
        lines.append("  </dict>")
    }

    lines.append(contentsOf: [
        "  <key>StandardOutPath</key>",
        "  <string>\(xmlEscape(logPath))</string>",
        "  <key>StandardErrorPath</key>",
        "  <string>\(xmlEscape(logPath))</string>",
        "</dict>",
        "</plist>",
    ])
    return lines.joined(separator: "\n") + "\n"
}

enum CliInstallError: Error, LocalizedError {
    case bundledBinaryMissing(String)
    case unsafeTargetDirectory(String)
    case writeFailed(String)

    var errorDescription: String? {
        switch self {
        case .bundledBinaryMissing(let path):
            return "Bundled CLI binary not found at \(path)"
        case .unsafeTargetDirectory(let path):
            return "Refusing to write into non-directory or symlink path \(path)"
        case .writeFailed(let detail):
            return detail
        }
    }
}

func installBundledCliAtomically(from sourcePath: String, to targetPath: String) throws {
    let fm = FileManager.default
    guard fm.isExecutableFile(atPath: sourcePath) else {
        throw CliInstallError.bundledBinaryMissing(sourcePath)
    }

    let targetDir = (targetPath as NSString).deletingLastPathComponent
    var dirStat = stat()
    if lstat(targetDir, &dirStat) == 0 {
        let mode = dirStat.st_mode & S_IFMT
        if mode != S_IFDIR {
            throw CliInstallError.unsafeTargetDirectory(targetDir)
        }
    } else {
        try fm.createDirectory(atPath: targetDir, withIntermediateDirectories: true)
    }

    let data = try Data(contentsOf: URL(fileURLWithPath: sourcePath))
    let tmpName = ".huma.tmp.\(ProcessInfo.processInfo.processIdentifier).\(UUID().uuidString)"
    let tmpPath = (targetDir as NSString).appendingPathComponent(tmpName)

    let fd = open(tmpPath, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, 0o755)
    guard fd >= 0 else {
        throw CliInstallError.writeFailed("open(\(tmpPath)) failed with errno \(errno)")
    }

    var writeSucceeded = false
    defer {
        close(fd)
        if !writeSucceeded {
            unlink(tmpPath)
        }
    }

    try data.withUnsafeBytes { rawBuf in
        guard let base = rawBuf.baseAddress else { return }
        var totalWritten = 0
        while totalWritten < rawBuf.count {
            let written = Darwin.write(fd, base.advanced(by: totalWritten), rawBuf.count - totalWritten)
            if written < 0 {
                if errno == EINTR { continue }
                throw CliInstallError.writeFailed("write failed with errno \(errno)")
            }
            totalWritten += written
        }
    }

    if fchmod(fd, 0o755) != 0 {
        throw CliInstallError.writeFailed("fchmod failed with errno \(errno)")
    }

    // Atomic rename replaces any existing file or symlink at targetPath without following symlinks
    if rename(tmpPath, targetPath) != 0 {
        throw CliInstallError.writeFailed("rename failed with errno \(errno)")
    }
    writeSucceeded = true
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

func runProcessSync(
    executablePath: String,
    arguments: [String],
    environment: [String: String]
) -> (Int32, String, String) {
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
        return (proc.terminationStatus, stdout, stderr)
    } catch {
        return (-1, "", error.localizedDescription)
    }
}

func runProcessInBackground(
    executablePath: String,
    arguments: [String],
    environment: [String: String],
    completion: @escaping @Sendable (Int32, String, String) -> Void
) {
    DispatchQueue.global(qos: .utility).async {
        let result = runProcessSync(
            executablePath: executablePath,
            arguments: arguments,
            environment: environment
        )
        completion(result.0, result.1, result.2)
    }
}

// MARK: - Menu Bar Controller

@MainActor
final class HumaMenuBarController: NSObject, NSApplicationDelegate, NSMenuDelegate {
    private enum StatusBadgeKind: Hashable {
        case none
        case active
        case dimmed
        case error
    }

    private let config: AppConfig
    private var statusItem: NSStatusItem?
    private let menu = NSMenu()
    private var pollTimer: Timer?
    private var sigTermSource: DispatchSourceSignal?
    private var sigIntSource: DispatchSourceSignal?

    private var bundledMenuBarReps: [(scale: Int, image: CGImage)] = []
    private var menuBarIconLoaded = false
    private var cachedMenuBarIcons: [StatusBadgeKind: NSImage] = [:]

    private var daemonState: DaemonStateModel?
    private var daemonControl: DaemonControlModel?
    private var daemonRunning = false
    private var humaConfig: HumaConfigModel?
    private var updateCache: UpdateCheckModel?
    private var autostartInstalled = false
    private var recentSessions: [SessionSummaryModel] = []
    private var sessionsLoadedOnce = false
    private var sessionsRefreshing = false
    private var lastSessionsFetchAt: Date = .distantPast

    private var localCliExists = false
    private var localCliVersion: String?
    private var localCliChecking = false
    private var lastLocalCliCheckAt: Date = .distantPast

    private var busyAction = false
    private var temporaryBanner: String?
    private var bannerClearWorkItem: DispatchWorkItem?

    init(config: AppConfig) {
        self.config = config
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        installSignalHandlers()

        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.menu = menu
        menu.delegate = self
        menu.autoenablesItems = false
        statusItem = item

        refreshLocalFiles()
        rebuildMenu()

        ensureDaemonStartedOnLaunch()
        refreshSessionsInBackground(force: true)
        refreshLocalCliStatusInBackground(force: true)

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
    }

    func menuWillOpen(_ menu: NSMenu) {
        refreshLocalFiles()
        rebuildMenu()
        if Date().timeIntervalSince(lastSessionsFetchAt) > 15.0 {
            refreshSessionsInBackground(force: false)
        }
        if Date().timeIntervalSince(lastLocalCliCheckAt) > 15.0 {
            refreshLocalCliStatusInBackground(force: false)
        }
    }

    @objc private func handlePollTimer(_ timer: Timer) {
        refreshLocalFiles()
        updateStatusBarButton()
        if Date().timeIntervalSince(lastSessionsFetchAt) > 60.0 {
            refreshSessionsInBackground(force: false)
        }
    }

    private func installSignalHandlers() {
        signal(SIGTERM, SIG_IGN)
        signal(SIGINT, SIG_IGN)

        let termSrc = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        termSrc.setEventHandler {
            MainActor.assumeIsolated {
                NSApplication.shared.terminate(nil)
            }
        }
        termSrc.resume()
        sigTermSource = termSrc

        let intSrc = DispatchSource.makeSignalSource(signal: SIGINT, queue: .main)
        intSrc.setEventHandler {
            MainActor.assumeIsolated {
                NSApplication.shared.terminate(nil)
            }
        }
        intSrc.resume()
        sigIntSource = intSrc
    }

    private func currentL10n() -> L10n {
        L10n(locale: AppLocale.detect(configLanguage: humaConfig?.language))
    }

    private func isDaemonPaused() -> Bool {
        if let ctrlPaused = daemonControl?.paused {
            return ctrlPaused
        }
        return daemonState?.paused ?? false
    }

    private func hasConfiguredRemote() -> Bool {
        if let remotes = humaConfig?.remotes, !remotes.isEmpty {
            return true
        }
        return false
    }

    private func shouldShowInstallCliItem() -> (show: Bool, isUpgrade: Bool) {
        guard config.hasBundledCli() else { return (false, false) }
        if !localCliExists {
            return (true, false)
        }
        if let installed = localCliVersion,
           isVersionNewer(config.currentVersion, than: installed) {
            return (true, true)
        }
        return (false, false)
    }

    private func ensureDaemonStartedOnLaunch() {
        guard !config.noAutoDaemon else { return }
        guard !daemonRunning else { return }
        guard !isDaemonPaused() else { return }
        if UserDefaults.standard.bool(forKey: AppConfig.daemonUserStoppedDefaultsKey) {
            return
        }
        runHumaAction(["daemon", "start", "--json"], markBusy: false) { [weak self] in
            self?.refreshSessionsInBackground(force: true)
        }
    }

    private func refreshLocalFiles() {
        daemonState = decodeJsonFile(config.daemonStatePath, as: DaemonStateModel.self)
        daemonControl = decodeJsonFile(config.daemonControlPath, as: DaemonControlModel.self)
        humaConfig = decodeJsonFile(config.configPath, as: HumaConfigModel.self)
        updateCache = decodeJsonFile(config.updateCachePath, as: UpdateCheckModel.self)
        autostartInstalled = FileManager.default.fileExists(atPath: config.launchAgentMenubarPlistPath)
        localCliExists = FileManager.default.isExecutableFile(atPath: config.localCliPath)
        if !localCliExists {
            localCliVersion = nil
        }

        if let pid = readPidFromFile(config.daemonPidPath) ?? daemonState?.pid {
            daemonRunning = isPidAlive(pid)
        } else {
            daemonRunning = false
        }
    }

    private func refreshLocalCliStatusInBackground(force: Bool) {
        if localCliChecking && !force { return }
        lastLocalCliCheckAt = Date()

        let localPath = config.localCliPath
        guard FileManager.default.isExecutableFile(atPath: localPath) else {
            localCliExists = false
            localCliVersion = nil
            return
        }
        localCliExists = true

        // If ~/.local/bin/huma resolves directly to the bundled CLI, it matches currentVersion.
        if let bundled = config.bundledCliPath {
            let localReal = URL(fileURLWithPath: localPath).resolvingSymlinksInPath().path
            let bundledReal = URL(fileURLWithPath: bundled).resolvingSymlinksInPath().path
            if localReal == bundledReal {
                localCliVersion = config.currentVersion
                return
            }
        }

        localCliChecking = true
        let env = config.subprocessEnvironment(forBin: localPath)
        runProcessInBackground(executablePath: localPath, arguments: ["--version"], environment: env) { [weak self] code, stdout, _ in
            let parsed = code == 0 ? parseVersionOutput(stdout) : nil
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let self = self else { return }
                    self.localCliChecking = false
                    self.localCliVersion = parsed
                    self.rebuildMenu()
                }
            }
        }
    }

    private func computeStatusVisuals(l10n: L10n) -> (symbol: String, badge: StatusBadgeKind, headline: String) {
        let sessionsCount = daemonState?.trackedSessionsCount ?? recentSessions.count
        let phase = daemonState?.phase ?? "idle"
        let paused = isDaemonPaused()
        let pendingUpload = daemonState?.pendingUpload ?? false
        let pendingCommits = daemonState?.pendingUploadCommits ?? 0

        if busyAction {
            return ("icloud.and.arrow.up", .active, l10n.syncingNow)
        }

        if !daemonRunning {
            if let err = daemonState?.lastError, !err.isEmpty {
                return ("exclamationmark.triangle", .error, l10n.errorStatus(err))
            }
            return ("pause.circle", .dimmed, l10n.daemonStopped)
        }

        if phase == "error", let err = daemonState?.lastError, !err.isEmpty {
            return ("exclamationmark.triangle", .error, l10n.errorStatus(err))
        }

        if paused || phase == "paused" {
            return ("pause.circle", .dimmed, l10n.paused(sessionsCount))
        }

        if phase == "uploading" {
            return ("icloud.and.arrow.up", .active, l10n.uploading)
        }

        if phase == "snapshotting" {
            return ("arrow.triangle.2.circlepath", .active, l10n.snapshotting)
        }

        if phase == "watching" {
            return ("arrow.triangle.2.circlepath", .active, l10n.watching)
        }

        if pendingUpload || pendingCommits > 0 {
            return ("icloud.and.arrow.up", .active, l10n.waitingForIdle(pendingCommits))
        }

        return ("checkmark.icloud", .none, l10n.synced(sessionsCount))
    }

    private func loadBundledMenuBarRepsIfNeeded() {
        guard !menuBarIconLoaded else { return }
        menuBarIconLoaded = true

        guard let resUrl = Bundle.main.resourceURL else { return }
        let candidates: [(scale: Int, filename: String)] = [
            (1, "MenuBarIcon.png"),
            (2, "MenuBarIcon@2x.png"),
            (3, "MenuBarIcon@3x.png"),
        ]

        var reps: [(scale: Int, image: CGImage)] = []
        for candidate in candidates {
            let fileUrl = resUrl.appendingPathComponent(candidate.filename)
            guard let data = try? Data(contentsOf: fileUrl),
                  let rep = NSBitmapImageRep(data: data),
                  let cgImage = rep.cgImage else {
                continue
            }
            reps.append((scale: candidate.scale, image: cgImage))
        }
        bundledMenuBarReps = reps
    }

    private func renderMenuBarCGImage(base: CGImage, scale: Int, badge: StatusBadgeKind) -> CGImage? {
        let pixels = 18 * scale
        let s = CGFloat(scale)
        let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
        guard let ctx = CGContext(
            data: nil,
            width: pixels,
            height: pixels,
            bitsPerComponent: 8,
            bytesPerRow: pixels * 4,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else {
            return base
        }

        ctx.setAllowsAntialiasing(true)
        ctx.setShouldAntialias(true)
        ctx.interpolationQuality = .high
        ctx.clear(CGRect(x: 0, y: 0, width: pixels, height: pixels))
        ctx.draw(base, in: CGRect(x: 0, y: 0, width: pixels, height: pixels))

        let black = CGColor(red: 0, green: 0, blue: 0, alpha: 1.0)
        switch badge {
        case .none, .dimmed:
            break
        case .active:
            // Crisp bottom-right activity dot with transparent halo cutout
            let cx = 14.5 * s
            let cy = 3.5 * s
            let haloR = 3.1 * s
            let dotR = 2.0 * s
            ctx.saveGState()
            ctx.setBlendMode(.clear)
            ctx.fillEllipse(in: CGRect(x: cx - haloR, y: cy - haloR, width: haloR * 2, height: haloR * 2))
            ctx.restoreGState()
            ctx.setFillColor(black)
            ctx.fillEllipse(in: CGRect(x: cx - dotR, y: cy - dotR, width: dotR * 2, height: dotR * 2))
        case .error:
            // Crisp bottom-right warning badge with transparent halo and '!' cutout
            let cx = 13.8 * s
            let cy = 4.2 * s
            let haloR = 4.2 * s
            let badgeR = 3.2 * s
            ctx.saveGState()
            ctx.setBlendMode(.clear)
            ctx.fillEllipse(in: CGRect(x: cx - haloR, y: cy - haloR, width: haloR * 2, height: haloR * 2))
            ctx.restoreGState()

            ctx.setFillColor(black)
            ctx.fillEllipse(in: CGRect(x: cx - badgeR, y: cy - badgeR, width: badgeR * 2, height: badgeR * 2))

            ctx.saveGState()
            ctx.setBlendMode(.clear)
            // Exclamation stem (CoreGraphics origin is bottom-left)
            let stemW = 1.05 * s
            let stemH = 2.55 * s
            let stemRect = CGRect(x: cx - stemW * 0.5, y: cy - 0.15 * s, width: stemW, height: stemH)
            ctx.fill(stemRect)
            // Exclamation dot
            let dotSize = 1.05 * s
            let dotRect = CGRect(x: cx - dotSize * 0.5, y: cy - 1.95 * s, width: dotSize, height: dotSize)
            ctx.fillEllipse(in: dotRect)
            ctx.restoreGState()
        }

        return ctx.makeImage() ?? base
    }

    private func menuBarImage(for badge: StatusBadgeKind) -> NSImage? {
        loadBundledMenuBarRepsIfNeeded()
        guard !bundledMenuBarReps.isEmpty else { return nil }

        let cacheKey: StatusBadgeKind = (badge == .dimmed) ? .none : badge
        if let cached = cachedMenuBarIcons[cacheKey] {
            return cached
        }

        let targetSize = NSSize(width: 18, height: 18)
        let image = NSImage(size: targetSize)
        for rep in bundledMenuBarReps {
            guard let rendered = renderMenuBarCGImage(base: rep.image, scale: rep.scale, badge: cacheKey) else {
                continue
            }
            let bitmap = NSBitmapImageRep(cgImage: rendered)
            bitmap.size = targetSize
            image.addRepresentation(bitmap)
        }
        guard !image.representations.isEmpty else { return nil }
        image.isTemplate = true
        image.accessibilityDescription = "Huma"
        cachedMenuBarIcons[cacheKey] = image
        return image
    }

    private func updateStatusBarButton() {
        guard let button = statusItem?.button else { return }
        let l10n = currentL10n()
        let visuals = computeStatusVisuals(l10n: l10n)

        if let logoImage = menuBarImage(for: visuals.badge) {
            button.image = logoImage
            button.title = ""
            button.appearsDisabled = (visuals.badge == .dimmed)
        } else if let fallback = NSImage(systemSymbolName: visuals.symbol, accessibilityDescription: "Huma") {
            fallback.isTemplate = true
            button.image = fallback
            button.title = ""
            button.appearsDisabled = (visuals.badge == .dimmed)
        } else {
            button.image = nil
            button.title = "Huma"
            button.appearsDisabled = false
        }

        let tipSuffix = temporaryBanner ?? visuals.headline
        button.toolTip = "Huma — \(tipSuffix)"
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
        if let stateImg = NSImage(systemSymbolName: visuals.symbol, accessibilityDescription: nil) {
            stateImg.isTemplate = true
            statusLine.image = stateImg
        }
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

        // 2. Prominent one-click Cloudflare R2 setup when no remote is configured
        if !hasConfiguredRemote() {
            let connectItem = NSMenuItem(
                title: l10n.connectCloudStorage,
                action: #selector(handleConnectCloudStorage),
                keyEquivalent: ""
            )
            connectItem.target = self
            connectItem.image = NSImage(systemSymbolName: "icloud.and.arrow.up", accessibilityDescription: nil)
            menu.addItem(connectItem)
            menu.addItem(NSMenuItem.separator())
        }

        // 3. Sync & Upload Now
        let syncItem = NSMenuItem(
            title: busyAction ? l10n.syncingNow : l10n.syncNow,
            action: #selector(handleSyncNow),
            keyEquivalent: "s"
        )
        syncItem.target = self
        syncItem.isEnabled = !busyAction
        menu.addItem(syncItem)

        // 4. Pause / Resume Auto-Sync
        let isPaused = isDaemonPaused()
        let pauseItem = NSMenuItem(
            title: isPaused ? l10n.resumeAutoSync : l10n.pauseAutoSync,
            action: #selector(handleTogglePause),
            keyEquivalent: "p"
        )
        pauseItem.target = self
        pauseItem.isEnabled = !busyAction
        menu.addItem(pauseItem)

        menu.addItem(NSMenuItem.separator())

        // 5. Recent Sessions Submenu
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
                let turnsSuffix = session.turnCount.map { " · \($0)t" } ?? ""
                let label = "\(clipped) [\(session.meta.sourceHarness)]\(turnsSuffix)"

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

        // 6. Update Available / Check for Updates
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

        // 7. One-click Install / Update CLI to ~/.local/bin
        let cliPrompt = shouldShowInstallCliItem()
        if cliPrompt.show {
            let cliTitle = cliPrompt.isUpgrade ? l10n.updateCli(config.currentVersion) : l10n.installCli
            let cliItem = NSMenuItem(
                title: cliTitle,
                action: #selector(handleInstallCli),
                keyEquivalent: ""
            )
            cliItem.target = self
            cliItem.isEnabled = !busyAction
            menu.addItem(cliItem)
        }

        menu.addItem(NSMenuItem.separator())

        // 8. Launch at Login toggle (self-contained LaunchAgent)
        let loginItem = NSMenuItem(
            title: l10n.launchAtLogin,
            action: #selector(handleToggleAutostart),
            keyEquivalent: ""
        )
        loginItem.target = self
        loginItem.state = autostartInstalled ? .on : .off
        menu.addItem(loginItem)

        // 9. Open Daemon Log
        let logItem = NSMenuItem(
            title: l10n.openDaemonLog,
            action: #selector(handleOpenLog),
            keyEquivalent: "l"
        )
        logItem.target = self
        menu.addItem(logItem)

        // 10. Start / Stop Daemon
        let daemonActionItem = NSMenuItem(
            title: daemonRunning ? l10n.stopDaemon : l10n.startDaemon,
            action: #selector(handleToggleDaemon),
            keyEquivalent: ""
        )
        daemonActionItem.target = self
        daemonActionItem.isEnabled = !busyAction
        menu.addItem(daemonActionItem)

        menu.addItem(NSMenuItem.separator())

        // 11. Quit Huma
        let quitItem = NSMenuItem(
            title: l10n.quitApp,
            action: #selector(handleQuit),
            keyEquivalent: "q"
        )
        quitItem.target = self
        menu.addItem(quitItem)
    }

    // MARK: - Subprocess & Terminal Actions

    private func runHumaAction(
        _ subArgs: [String],
        markBusy: Bool = true,
        onDone: (@MainActor @Sendable () -> Void)? = nil
    ) {
        if markBusy {
            busyAction = true
            rebuildMenu()
        }
        let bin = config.resolvedHumaBin()
        let args = config.humaArguments(subArgs)
        let env = config.subprocessEnvironment(forBin: bin)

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

    private func openHumaCommandInTerminal(
        _ subArgs: [String],
        fallbackUrl: URL? = nil,
        fallbackAction: (@MainActor @Sendable () -> Void)? = nil
    ) {
        let bin = config.resolvedHumaBin()
        var rawParts: [String] = [bin]
        rawParts.append(contentsOf: config.humaArguments(subArgs))

        // Refuse AppleScript Terminal invocation if any path/arg contains control chars (e.g. CR/LF)
        let hasControlChars = rawParts.contains { part in
            part.unicodeScalars.contains { $0.value < 0x20 || $0.value == 0x7F }
        }
        if hasControlChars {
            if let url = fallbackUrl {
                NSWorkspace.shared.open(url)
            } else {
                fallbackAction?()
            }
            return
        }

        let shellCmd = rawParts.map { shellSingleQuote($0) }.joined(separator: " ")
        let escapedCmd = appleScriptStringEscape(shellCmd)
        let script = "tell application \"Terminal\"\nactivate\ndo script \"\(escapedCmd)\"\nend tell"

        runProcessInBackground(
            executablePath: "/usr/bin/osascript",
            arguments: ["-e", script],
            environment: config.subprocessEnvironment(forBin: bin)
        ) { code, _, _ in
            if code != 0 {
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        if let url = fallbackUrl {
                            NSWorkspace.shared.open(url)
                        } else {
                            fallbackAction?()
                        }
                    }
                }
            }
        }
    }

    private func refreshSessionsInBackground(force: Bool) {
        if sessionsRefreshing && !force { return }
        sessionsRefreshing = true
        lastSessionsFetchAt = Date()

        let bin = config.resolvedHumaBin()
        let args = config.humaArguments(["list", "--all", "--json"])
        let env = config.subprocessEnvironment(forBin: bin)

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

    @objc private func handleConnectCloudStorage() {
        let l10n = currentL10n()
        showTemporaryBanner(l10n.openingCloudSetup)
        openHumaCommandInTerminal(["mount", "cloudflare"])
    }

    @objc private func handleInstallCli() {
        guard let bundledPath = config.bundledCliPath else { return }
        let targetPath = config.localCliPath
        let version = config.currentVersion
        busyAction = true
        rebuildMenu()

        DispatchQueue.global(qos: .utility).async { [weak self] in
            var installErr: String? = nil
            do {
                try installBundledCliAtomically(from: bundledPath, to: targetPath)
            } catch {
                installErr = error.localizedDescription
            }
            let finalErr = installErr

            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let self = self else { return }
                    self.busyAction = false
                    self.refreshLocalFiles()
                    let l10n = self.currentL10n()
                    if let err = finalErr {
                        self.showTemporaryBanner(l10n.cliInstallFailed(err))
                    } else {
                        self.localCliExists = true
                        self.localCliVersion = version
                        self.showTemporaryBanner(l10n.cliInstalledNotice)
                    }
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
        let isPaused = isDaemonPaused()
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
        // If running from the bundled CLI inside Huma.app, always direct users to the official HTTPS release page
        // so updating never mutates files inside the signed .app bundle.
        if config.isUsingBundledCli() {
            let releaseUrl = safeUrl ?? URL(string: "https://github.com/langchou/huma/releases/latest")!
            NSWorkspace.shared.open(releaseUrl)
            return
        }
        openHumaCommandInTerminal(["update"], fallbackUrl: safeUrl) { [weak self] in
            self?.runHumaAction(["update"])
        }
    }

    @objc private func handleToggleAutostart() {
        let shouldEnable = !autostartInstalled
        let plistPath = config.launchAgentMenubarPlistPath
        let executablePath = config.appExecutablePath
        let logPath = config.appLogPath
        let label = AppConfig.bundleIdentifier
        let uid = getuid()
        let guiDomain = "gui/\(uid)"
        let launchedByOwnAgent = ProcessInfo.processInfo.environment["XPC_SERVICE_NAME"] == label

        var mutableExtraArgs: [String] = []
        var mutableAgentEnv: [String: String] = [:]
        if config.isCustomHome {
            mutableExtraArgs.append(contentsOf: ["--home", config.humaHome])
            mutableAgentEnv["HUMA_HOME"] = config.humaHome
        }
        if let hh = config.harnessHome, !hh.isEmpty {
            mutableExtraArgs.append(contentsOf: ["--harness-home", hh])
            mutableAgentEnv["HUMA_HARNESS_HOME"] = hh
        }
        let extraArgs = mutableExtraArgs
        let agentEnv = mutableAgentEnv
        let env = config.subprocessEnvironment()

        DispatchQueue.global(qos: .utility).async { [weak self] in
            var errMsg: String? = nil
            let fm = FileManager.default

            if shouldEnable {
                let dir = (plistPath as NSString).deletingLastPathComponent
                let logDir = (logPath as NSString).deletingLastPathComponent
                do {
                    try fm.createDirectory(atPath: dir, withIntermediateDirectories: true)
                    try fm.createDirectory(atPath: logDir, withIntermediateDirectories: true)
                    let xml = buildStandaloneLaunchAgentPlistXml(
                        label: label,
                        executablePath: executablePath,
                        extraArguments: extraArgs,
                        environmentVariables: agentEnv,
                        logPath: logPath
                    )
                    try xml.write(toFile: plistPath, atomically: true, encoding: .utf8)
                } catch {
                    errMsg = error.localizedDescription
                }

                if errMsg == nil {
                    _ = runProcessSync(
                        executablePath: "/bin/launchctl",
                        arguments: ["enable", "\(guiDomain)/\(label)"],
                        environment: env
                    )
                    if !launchedByOwnAgent {
                        _ = runProcessSync(
                            executablePath: "/bin/launchctl",
                            arguments: ["bootout", guiDomain, plistPath],
                            environment: env
                        )
                        let bootRes = runProcessSync(
                            executablePath: "/bin/launchctl",
                            arguments: ["bootstrap", guiDomain, plistPath],
                            environment: env
                        )
                        if bootRes.0 != 0 {
                            _ = runProcessSync(
                                executablePath: "/bin/launchctl",
                                arguments: ["load", "-w", plistPath],
                                environment: env
                            )
                        }
                    }
                }
            } else {
                if launchedByOwnAgent {
                    _ = runProcessSync(
                        executablePath: "/bin/launchctl",
                        arguments: ["disable", "\(guiDomain)/\(label)"],
                        environment: env
                    )
                } else {
                    let outRes = runProcessSync(
                        executablePath: "/bin/launchctl",
                        arguments: ["bootout", guiDomain, plistPath],
                        environment: env
                    )
                    if outRes.0 != 0 {
                        _ = runProcessSync(
                            executablePath: "/bin/launchctl",
                            arguments: ["unload", "-w", plistPath],
                            environment: env
                        )
                    }
                }
                if fm.fileExists(atPath: plistPath) {
                    do {
                        try fm.removeItem(atPath: plistPath)
                    } catch {
                        errMsg = error.localizedDescription
                    }
                }
            }

            let finalErr = errMsg
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let self = self else { return }
                    self.refreshLocalFiles()
                    let l10n = self.currentL10n()
                    if let err = finalErr {
                        self.showTemporaryBanner(l10n.launchAtLoginFailed(err))
                    } else {
                        self.showTemporaryBanner(
                            self.autostartInstalled ? l10n.launchAtLoginEnabled : l10n.launchAtLoginDisabled
                        )
                    }
                }
            }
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
            UserDefaults.standard.set(true, forKey: AppConfig.daemonUserStoppedDefaultsKey)
            runHumaAction(["daemon", "stop", "--json"])
        } else {
            UserDefaults.standard.set(false, forKey: AppConfig.daemonUserStoppedDefaultsKey)
            runHumaAction(["daemon", "start", "--json"])
        }
    }

    @objc private func handleQuit() {
        NSApplication.shared.terminate(nil)
    }
}

// MARK: - Entrypoint

MainActor.assumeIsolated {
    // Native single-instance enforcement: exit cleanly if Huma.app is already running.
    let currentPid = ProcessInfo.processInfo.processIdentifier
    let otherInstances = NSRunningApplication
        .runningApplications(withBundleIdentifier: AppConfig.bundleIdentifier)
        .filter { $0.processIdentifier != currentPid && !$0.isTerminated }
    if !otherInstances.isEmpty {
        exit(0)
    }

    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let controller = HumaMenuBarController(config: AppConfig.parse())
    app.delegate = controller
    withExtendedLifetime(controller) {
        app.run()
    }
}
