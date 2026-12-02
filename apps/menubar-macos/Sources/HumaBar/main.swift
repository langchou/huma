import AppKit
import CoreGraphics
import Darwin
import Foundation

// MARK: - Configuration

struct AppConfig: Sendable {
    static let bundleIdentifier = "dev.huma.menubar"
    static let daemonUserStoppedDefaultsKey = "huma.daemonUserStopped"
    static let justUpdatedToVersionDefaultsKey = "huma.justUpdatedToVersion"

    let humaHome: String
    let explicitHumaBin: String?
    let humaScript: String?
    let harnessHome: String?
    let currentVersion: String
    let bundledCliPath: String?
    let appExecutablePath: String
    let noAutoDaemon: Bool
    let noAutoUpdateCheck: Bool

    var daemonStatePath: String { (humaHome as NSString).appendingPathComponent("daemon-state.json") }
    var daemonControlPath: String { (humaHome as NSString).appendingPathComponent("daemon-control.json") }
    var daemonPidPath: String { (humaHome as NSString).appendingPathComponent("daemon.pid") }
    var daemonLogPath: String { (humaHome as NSString).appendingPathComponent("daemon.log") }
    var appLogPath: String { (humaHome as NSString).appendingPathComponent("huma-app.log") }
    var relaunchLogPath: String { (humaHome as NSString).appendingPathComponent("relaunch.log") }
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

        let noUpdateEnv = env["HUMA_NO_UPDATE_CHECK"]?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let noAutoUpdateCheck = args.contains("--no-auto-update-check")
            || noUpdateEnv == "1"
            || noUpdateEnv == "true"
            || noUpdateEnv == "yes"

        return AppConfig(
            humaHome: home,
            explicitHumaBin: explicitBin,
            humaScript: (script?.isEmpty == false) ? script : nil,
            harnessHome: (harnessHome?.isEmpty == false) ? harnessHome : nil,
            currentVersion: version,
            bundledCliPath: bundledCliPath,
            appExecutablePath: executablePath,
            noAutoDaemon: noAutoDaemon,
            noAutoUpdateCheck: noAutoUpdateCheck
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
    let releaseNotes: String?
    let highlights: [String]?
    let publishedAt: String?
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
        let display = displayVersion(ver)
        return isZh ? "发现新版本 \(display)…" : "Update Available: \(display)…"
    }

    var checkForUpdates: String { isZh ? "检查更新…" : "Check for Updates…" }
    var checkingForUpdates: String { isZh ? "正在检查更新…" : "Checking for updates…" }

    func downloadingUpdate(_ ver: String, percent: Int?) -> String {
        let display = displayVersion(ver)
        if let pct = percent {
            let clamped = min(100, max(0, pct))
            return isZh ? "正在下载 \(display) (\(clamped)%)…" : "Downloading \(display) (\(clamped)%)…"
        }
        return isZh ? "正在下载 \(display)…" : "Downloading \(display)…"
    }

    func menuDownloadingUpdate(_ snapshot: DownloadProgressSnapshot) -> String {
        let display = displayVersion(snapshot.version)
        var detailParts: [String] = []
        if let pct = snapshot.percent {
            detailParts.append("\(min(100, max(0, pct)))%")
        }
        let speed = formatTransferSpeed(snapshot.bytesPerSecond)
        if !speed.isEmpty {
            detailParts.append(speed)
        }
        if !detailParts.isEmpty {
            let detail = detailParts.joined(separator: " · ")
            return isZh ? "正在下载 \(display) (\(detail))…" : "Downloading \(display) (\(detail))…"
        }
        return isZh ? "正在下载 \(display)…" : "Downloading \(display)…"
    }

    func reconnectingUpdate(attempt: Int, maxAttempts: Int) -> String {
        isZh ? "正在重连 (\(attempt)/\(maxAttempts))…" : "Reconnecting (\(attempt)/\(maxAttempts))…"
    }

    var verifyingSha256: String { isZh ? "正在校验 SHA-256…" : "Verifying SHA-256…" }
    var unpackingUpdate: String { isZh ? "正在解压并验证…" : "Unpacking & Verifying…" }
    var installingAndRelaunching: String { isZh ? "正在安装并重启…" : "Installing & Relaunching…" }

    func menuRestartToUpdate(_ ver: String) -> String {
        let display = displayVersion(ver)
        return isZh ? "重启以更新到 \(display)" : "Restart to Update to \(display)"
    }

    func menuVersionFooter(_ ver: String) -> String {
        "Huma \(displayVersion(ver))"
    }

    func updatedToVersionBanner(_ ver: String) -> String {
        let display = displayVersion(ver)
        return isZh ? "已更新至 \(display)" : "Updated to \(display)"
    }

    // Update Window UI strings
    var updateWindowTitle: String { isZh ? "Huma 软件更新" : "Huma Software Update" }
    var windowCheckingTitle: String { isZh ? "正在检查新版本…" : "Checking for updates…" }
    var windowUpToDateTitle: String { isZh ? "当前已是最新版本" : "Huma is up to date" }

    func windowLastChecked(_ rel: String) -> String {
        isZh ? "上次检查：\(rel)" : "Last checked: \(rel)"
    }

    var windowCheckAgainButton: String { isZh ? "重新检查" : "Check Again" }
    var windowRemindIn3DaysButton: String { isZh ? "3 天后提醒" : "Remind in 3 Days" }
    var windowSkipVersionButton: String { isZh ? "跳过此版本" : "Skip Version" }
    var windowDownloadAndInstallButton: String { isZh ? "下载并安装" : "Download & Install" }
    var windowOpenBrowserEscapeButton: String { isZh ? "在浏览器打开下载页" : "Open Release Page" }
    var cancelButton: String { isZh ? "取消" : "Cancel" }
    var windowPhaseDownloadingSub: String {
        isZh ? "支持 HTTP 断点续传与网络波动自动重连。" : "Resumable download with automatic reconnect."
    }
    var windowPhaseReconnectingSub: String {
        isZh ? "连接已中断，正在从已下载断点自动恢复…" : "Connection dropped; resuming from last byte…"
    }
    var windowPhaseVerifyingSub: String {
        isZh ? "正在校验 SHA-256 摘要以确保安装包完整无篡改…" : "Verifying SHA-256 checksum against signed manifest…"
    }
    var windowPhaseUnpackingSub: String {
        isZh ? "正在解压安装包并校验代码签名与包结构…" : "Unpacking archive and verifying code signature…"
    }

    func windowReadyToRestartTitle(_ ver: String) -> String {
        let display = displayVersion(ver)
        return isZh ? "\(display) 已就绪，重启后生效" : "\(display) is Ready to Install"
    }

    var windowDaemonBusyNotice: String {
        isZh
            ? "后台守护进程正在同步或上传会话。立即重启会优雅交接并在新版本启动后自动继续。"
            : "Huma daemon is actively syncing/uploading. Restarting will cleanly hand off and resume on launch."
    }

    var windowLaterInstallOnQuitButton: String { isZh ? "稍后（退出时自动安装）" : "Later (Install on Quit)" }
    var windowRestartToUpdateButton: String { isZh ? "立即重启并更新" : "Restart to Update" }
    var windowOpenApplicationsButton: String { isZh ? "打开「应用程序」" : "Open Applications" }

    var prefsHeader: String { isZh ? "更新偏好设置" : "Update Preferences" }
    var prefsAutoCheck: String { isZh ? "自动检查更新" : "Automatically check for updates" }
    func prefsIntervalOption(hours: Int) -> String {
        isZh ? "每 \(hours) 小时" : "Every \(hours)h"
    }
    var prefsAutoDownload: String { isZh ? "后台自动下载更新" : "Download updates automatically in background" }
    var prefsMirrorLabel: String { isZh ? "下载镜像" : "Download Mirror" }
    var prefsMirrorPlaceholder: String { isZh ? "https://...（可选）" : "https://... (optional)" }
    var prefsApplyButton: String { isZh ? "应用" : "Apply" }
    var prefsMirrorInvalidError: String {
        isZh ? "请输入有效的 HTTPS 镜像地址（不含用户名和密码）。" : "Enter a valid HTTPS mirror URL (without credentials)."
    }

    var noReleaseNotes: String {
        isZh ? "该版本暂未提供更新说明。" : "No release notes provided for this version."
    }

    var installAndRelaunchButton: String { isZh ? "立即更新并重启" : "Install & Relaunch" }
    var laterButton: String { isZh ? "稍后" : "Later" }
    var releaseNotesButton: String { isZh ? "查看发布页" : "Release Page" }
    var openReleasesButton: String { isZh ? "查看发布页" : "Open Release Page" }
    var retryButton: String { isZh ? "重试" : "Retry" }
    var closeButton: String { isZh ? "关闭" : "Close" }
    var okButton: String { isZh ? "好" : "OK" }
    var updateCheckFailedTitle: String { isZh ? "检查更新失败" : "Update Check Failed" }
    var updateInstallFailedTitle: String { isZh ? "更新 Huma 失败" : "Update Failed" }
    var cannotUpdateInPlaceTitle: String { isZh ? "无法在当前位置直接更新" : "Cannot Update in Current Location" }

    private func displayVersion(_ ver: String) -> String {
        let trimmed = ver.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasPrefix("v") || trimmed.hasPrefix("V") {
            return "v\(trimmed.dropFirst())"
        }
        return "v\(trimmed)"
    }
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

enum SemverPrereleaseIdentifier: Equatable, Comparable, Sendable {
    case number(Int)
    case text(String)

    static func < (lhs: SemverPrereleaseIdentifier, rhs: SemverPrereleaseIdentifier) -> Bool {
        switch (lhs, rhs) {
        case (.number(let a), .number(let b)):
            return a < b
        case (.number, .text):
            return true
        case (.text, .number):
            return false
        case (.text(let a), .text(let b)):
            return a < b
        }
    }
}

struct ParsedSemver: Equatable, Comparable, Sendable {
    let major: Int
    let minor: Int
    let patch: Int
    let prerelease: [SemverPrereleaseIdentifier]
    let build: [String]
    let normalized: String

    static func < (lhs: ParsedSemver, rhs: ParsedSemver) -> Bool {
        if lhs.major != rhs.major { return lhs.major < rhs.major }
        if lhs.minor != rhs.minor { return lhs.minor < rhs.minor }
        if lhs.patch != rhs.patch { return lhs.patch < rhs.patch }

        let lPre = lhs.prerelease
        let rPre = rhs.prerelease
        if lPre.isEmpty && rPre.isEmpty { return false }
        if lPre.isEmpty && !rPre.isEmpty { return false }
        if !lPre.isEmpty && rPre.isEmpty { return true }

        let maxCount = max(lPre.count, rPre.count)
        for i in 0..<maxCount {
            if i >= lPre.count { return true }
            if i >= rPre.count { return false }
            if lPre[i] != rPre[i] {
                return lPre[i] < rPre[i]
            }
        }
        return false
    }

    static func == (lhs: ParsedSemver, rhs: ParsedSemver) -> Bool {
        // SemVer 2.0.0 section 10: build metadata does not affect precedence
        return lhs.major == rhs.major
            && lhs.minor == rhs.minor
            && lhs.patch == rhs.patch
            && lhs.prerelease == rhs.prerelease
    }
}

func parseSemver(_ raw: String) -> ParsedSemver? {
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    let pattern = #"^[vV]?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$"#
    guard let regex = try? NSRegularExpression(pattern: pattern),
          let match = regex.firstMatch(in: trimmed, range: NSRange(trimmed.startIndex..., in: trimmed)),
          match.numberOfRanges >= 4,
          let majorRange = Range(match.range(at: 1), in: trimmed),
          let minorRange = Range(match.range(at: 2), in: trimmed),
          let patchRange = Range(match.range(at: 3), in: trimmed),
          let major = Int(trimmed[majorRange]),
          let minor = Int(trimmed[minorRange]),
          let patch = Int(trimmed[patchRange]) else {
        return nil
    }

    var prereleaseRaw: String? = nil
    var prerelease: [SemverPrereleaseIdentifier] = []
    if match.numberOfRanges > 4 && match.range(at: 4).location != NSNotFound,
       let preRange = Range(match.range(at: 4), in: trimmed) {
        let preStr = String(trimmed[preRange])
        prereleaseRaw = preStr
        prerelease = preStr.split(separator: ".").map { part in
            let s = String(part)
            if s.allSatisfy({ $0 >= "0" && $0 <= "9" }), let num = Int(s) {
                return .number(num)
            }
            return .text(s)
        }
    }

    var buildRaw: String? = nil
    var build: [String] = []
    if match.numberOfRanges > 5 && match.range(at: 5).location != NSNotFound,
       let buildRange = Range(match.range(at: 5), in: trimmed) {
        let bStr = String(trimmed[buildRange])
        buildRaw = bStr
        build = bStr.split(separator: ".").map(String.init)
    }

    var normalized = "\(major).\(minor).\(patch)"
    if let pre = prereleaseRaw {
        normalized += "-\(pre)"
    }
    if let b = buildRaw {
        normalized += "+\(b)"
    }

    return ParsedSemver(
        major: major,
        minor: minor,
        patch: patch,
        prerelease: prerelease,
        build: build,
        normalized: normalized
    )
}

func isValidSemver(_ raw: String) -> Bool {
    return parseSemver(raw) != nil
}

func normalizeSemver(_ raw: String) -> String {
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    if let parsed = parseSemver(trimmed) {
        return parsed.normalized
    }
    if trimmed.hasPrefix("v") || trimmed.hasPrefix("V") {
        return String(trimmed.dropFirst())
    }
    return trimmed
}

func compareSemver(_ a: String, _ b: String) -> Int? {
    guard let va = parseSemver(a), let vb = parseSemver(b) else {
        return nil
    }
    if va < vb { return -1 }
    if vb < va { return 1 }
    return 0
}

func parseSemverTuple(_ raw: String) -> (Int, Int, Int)? {
    guard let parsed = parseSemver(raw) else { return nil }
    return (parsed.major, parsed.minor, parsed.patch)
}

func parseVersionOutput(_ output: String) -> String? {
    let trimmed = output.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return nil }
    for token in trimmed.split(whereSeparator: { $0.isWhitespace }) {
        let candidate = String(token)
        if let parsed = parseSemver(candidate) {
            return parsed.normalized
        }
    }
    return nil
}

func isVersionNewer(_ candidate: String, than current: String) -> Bool {
    guard let cmp = compareSemver(candidate, current) else {
        return false
    }
    return cmp > 0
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
        "  <key>AbandonProcessGroup</key>",
        "  <true/>",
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

@discardableResult
func migrateLegacyLaunchAgentPlistIfNeeded(
    plistPath: String,
    expectedLabel: String = "dev.huma.menubar"
) -> Bool {
    var st = stat()
    guard lstat(plistPath, &st) == 0, (st.st_mode & S_IFMT) == S_IFREG else {
        return false
    }
    guard let data = try? Data(contentsOf: URL(fileURLWithPath: plistPath)),
          let raw = try? PropertyListSerialization.propertyList(from: data, options: [], format: nil),
          var dict = raw as? [String: Any],
          (dict["Label"] as? String) == expectedLabel else {
        return false
    }
    if (dict["AbandonProcessGroup"] as? Bool) == true {
        return false
    }
    dict["AbandonProcessGroup"] = true
    guard let updatedData = try? PropertyListSerialization.data(
        fromPropertyList: dict,
        format: .xml,
        options: 0
    ) else {
        return false
    }

    let parentDir = (plistPath as NSString).deletingLastPathComponent
    var dirStat = stat()
    guard lstat(parentDir, &dirStat) == 0, (dirStat.st_mode & S_IFMT) == S_IFDIR else {
        return false
    }

    let tmpName = ".huma-launchagent.tmp.\(ProcessInfo.processInfo.processIdentifier).\(UUID().uuidString)"
    let tmpPath = (parentDir as NSString).appendingPathComponent(tmpName)
    let fd = open(tmpPath, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, 0o644)
    guard fd >= 0 else { return false }

    var succeeded = false
    defer {
        close(fd)
        if !succeeded {
            unlink(tmpPath)
        }
    }

    let wroteAll: Bool = updatedData.withUnsafeBytes { rawBuf in
        guard let base = rawBuf.baseAddress else { return false }
        var total = 0
        while total < rawBuf.count {
            let n = Darwin.write(fd, base.advanced(by: total), rawBuf.count - total)
            if n < 0 {
                if errno == EINTR { continue }
                return false
            }
            total += n
        }
        return true
    }
    guard wroteAll, rename(tmpPath, plistPath) == 0 else {
        return false
    }
    succeeded = true
    return true
}

func shouldDisplayPostUpdateBanner(
    justUpdatedToVersion: String?,
    currentVersion: String
) -> String? {
    guard let raw = justUpdatedToVersion?.trimmingCharacters(in: .whitespacesAndNewlines),
          !raw.isEmpty,
          isValidSemver(raw),
          isValidSemver(currentVersion) else {
        return nil
    }
    let expected = normalizeSemver(raw)
    let actual = normalizeSemver(currentVersion)
    return (actual == expected) ? expected : nil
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
    private let updater: AppUpdater
    private var statusItem: NSStatusItem?
    private let menu = NSMenu()
    private var pollTimer: Timer?
    private var backgroundUpdateTimer: Timer?
    private var launchUpdateCheckWorkItem: DispatchWorkItem?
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
    private var latestReleaseInfo: AppUpdateReleaseInfo?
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
    private var updatePhase: AppUpdateProgressPhase?
    private var stagedUpdate: StagedAppUpdate?
    private var updatePreferences: UpdatePreferences = UpdatePreferences()
    private var activeDownloadCancellation: UpdateCancellationToken?
    private var updateWindowController: UpdateWindowController?
    private var updateWindowState: UpdateWindowState = .checking
    private var updateCheckInFlight = false
    private var promoteCheckToInteractive = false
    private var isShowingUpdateAlert = false
    private var isMenuOpen = false
    private var needsMenuRebuildOnClose = false
    private weak var liveStatusLineItem: NSMenuItem?
    private weak var liveUpdateActionItem: NSMenuItem?
    private weak var liveQuitItem: NSMenuItem?
    private var temporaryBanner: String?
    private var bannerClearWorkItem: DispatchWorkItem?

    init(config: AppConfig) {
        self.config = config
        self.updater = AppUpdater(config: config)
        super.init()
    }

    private var isUpdateBusy: Bool {
        guard let phase = updatePhase else { return false }
        if case .readyToRestart = phase {
            return false
        }
        return true
    }

    private var isInstallingUpdateNow: Bool {
        if case .installing = updatePhase { return true }
        return false
    }

    private func isDaemonActivelySyncing() -> Bool {
        if busyAction { return true }
        guard daemonRunning else { return false }
        let phase = daemonState?.phase ?? "idle"
        return phase == "uploading" || phase == "snapshotting"
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        installSignalHandlers()

        updatePreferences = UpdatePreferencesStore.load(configPath: config.configPath)

        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.menu = menu
        menu.delegate = self
        menu.autoenablesItems = false
        statusItem = item

        refreshLocalFiles()
        rebuildMenu()

        let plistPath = config.launchAgentMenubarPlistPath
        let bundleURL = Bundle.main.bundleURL
        DispatchQueue.global(qos: .utility).async {
            _ = migrateLegacyLaunchAgentPlistIfNeeded(
                plistPath: plistPath,
                expectedLabel: AppConfig.bundleIdentifier
            )
            _ = AppUpdater.cleanupRetiredBundles(forBundleURL: bundleURL)
        }

        consumePostUpdateBannerIfNeeded()
        ensureDaemonStartedOnLaunch()
        refreshSessionsInBackground(force: true)
        refreshLocalCliStatusInBackground(force: true)
        scheduleAutomaticUpdateChecks()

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
        backgroundUpdateTimer?.invalidate()
        launchUpdateCheckWorkItem?.cancel()
        activeDownloadCancellation?.cancel()
    }

    func menuWillOpen(_ menu: NSMenu) {
        isMenuOpen = true
        needsMenuRebuildOnClose = false
        refreshLocalFiles()
        rebuildMenu()
        if Date().timeIntervalSince(lastSessionsFetchAt) > 15.0 {
            refreshSessionsInBackground(force: false)
        }
        if Date().timeIntervalSince(lastLocalCliCheckAt) > 15.0 {
            refreshLocalCliStatusInBackground(force: false)
        }
    }

    func menuDidClose(_ menu: NSMenu) {
        isMenuOpen = false
        if needsMenuRebuildOnClose {
            needsMenuRebuildOnClose = false
            rebuildMenu()
        }
    }

    private func scheduleMenuRebuild() {
        if isMenuOpen {
            needsMenuRebuildOnClose = true
            updateStatusBarButton()
        } else {
            rebuildMenu()
        }
    }

    @objc private func handlePollTimer(_ timer: Timer) {
        refreshLocalFiles()
        updateStatusBarButton()
        if let staged = stagedUpdate,
           let win = updateWindowController,
           win.window?.isVisible == true,
           case .readyToRestart = updateWindowState {
            let l10n = currentL10n()
            let notes = AppUpdater.extractLocalizedReleaseNotes(staged.release.body, locale: l10n.locale)
            syncUpdateWindow(state: .readyToRestart(
                staged: staged,
                currentVersion: config.currentVersion,
                localizedNotes: notes,
                daemonSyncing: isDaemonActivelySyncing()
            ))
        }
        if Date().timeIntervalSince(lastSessionsFetchAt) > 60.0 {
            refreshSessionsInBackground(force: false)
        }
    }

    private func consumePostUpdateBannerIfNeeded() {
        let defaults = UserDefaults.standard
        let stored = defaults.string(forKey: AppConfig.justUpdatedToVersionDefaultsKey)
        guard stored != nil else { return }
        defaults.removeObject(forKey: AppConfig.justUpdatedToVersionDefaultsKey)
        defaults.synchronize()

        // Only display "Updated to vX.Y.Z" when the running bundle actually matches the target version
        // (suppressing false positive banners after a rolled-back swap).
        if let verifiedVersion = shouldDisplayPostUpdateBanner(
            justUpdatedToVersion: stored,
            currentVersion: config.currentVersion
        ) {
            showTemporaryBanner(currentL10n().updatedToVersionBanner(verifiedVersion), duration: 8.0)
        }
    }

    private func scheduleAutomaticUpdateChecks() {
        launchUpdateCheckWorkItem?.cancel()
        backgroundUpdateTimer?.invalidate()
        backgroundUpdateTimer = nil

        guard !config.noAutoUpdateCheck, updatePreferences.autoCheck else { return }

        let interval = updatePreferences.checkIntervalSeconds
        let launchWork = DispatchWorkItem { [weak self] in
            MainActor.assumeIsolated {
                guard let self = self else { return }
                guard self.updatePreferences.autoCheck else { return }
                self.refreshLocalFiles()
                if AppUpdater.isUpdateCacheStale(self.updateCache, interval: interval) {
                    self.performUpdateCheck(interactive: false)
                }
            }
        }
        launchUpdateCheckWorkItem = launchWork
        DispatchQueue.main.asyncAfter(
            deadline: .now() + AppUpdater.launchCheckDelaySeconds,
            execute: launchWork
        )

        backgroundUpdateTimer = Timer.scheduledTimer(
            timeInterval: interval,
            target: self,
            selector: #selector(handlePeriodicUpdateCheckTimer(_:)),
            userInfo: nil,
            repeats: true
        )
    }

    @objc private func handlePeriodicUpdateCheckTimer(_ timer: Timer) {
        performUpdateCheck(interactive: false)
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
                    self.scheduleMenuRebuild()
                }
            }
        }
    }

    private func updatePhaseLabel(_ phase: AppUpdateProgressPhase, l10n: L10n) -> (symbol: String, headline: String) {
        switch phase {
        case .checking:
            return ("arrow.triangle.2.circlepath", l10n.checkingForUpdates)
        case .downloading(let snapshot):
            return ("arrow.down.circle", l10n.menuDownloadingUpdate(snapshot))
        case .reconnecting(let snapshot):
            return ("wifi.exclamationmark", l10n.reconnectingUpdate(attempt: snapshot.attempt, maxAttempts: snapshot.maxAttempts))
        case .verifying:
            return ("checkmark.shield", l10n.verifyingSha256)
        case .unpacking:
            return ("shippingbox", l10n.unpackingUpdate)
        case .readyToRestart(let staged):
            return ("checkmark.circle", l10n.menuRestartToUpdate(staged.release.version))
        case .installing:
            return ("arrow.clockwise.circle", l10n.installingAndRelaunching)
        }
    }

    private func computeStatusVisuals(l10n: L10n) -> (symbol: String, badge: StatusBadgeKind, headline: String) {
        if let phase = updatePhase {
            // Keep status bar calm when staged & waiting quietly for restart; show active badge during live transfer/install
            switch phase {
            case .readyToRestart:
                break
            default:
                let phaseVisual = updatePhaseLabel(phase, l10n: l10n)
                return (phaseVisual.symbol, .active, phaseVisual.headline)
            }
        }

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

        let tipSuffix = (updatePhase != nil) ? visuals.headline : (temporaryBanner ?? visuals.headline)
        button.toolTip = "Huma — \(tipSuffix)"
    }

    private func showTemporaryBanner(_ text: String, duration: TimeInterval = 4.0) {
        bannerClearWorkItem?.cancel()
        temporaryBanner = text
        updateStatusBarButton()
        scheduleMenuRebuild()

        let work = DispatchWorkItem { [weak self] in
            MainActor.assumeIsolated {
                self?.temporaryBanner = nil
                self?.updateStatusBarButton()
                self?.scheduleMenuRebuild()
            }
        }
        bannerClearWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + duration, execute: work)
    }

    private func updateLiveProgressUI() {
        let l10n = currentL10n()
        updateStatusBarButton()
        if isMenuOpen, let phase = updatePhase {
            let visual = updatePhaseLabel(phase, l10n: l10n)
            if case .readyToRestart = phase {
                needsMenuRebuildOnClose = true
            } else {
                liveStatusLineItem?.title = visual.headline
                if let stateImg = NSImage(systemSymbolName: visual.symbol, accessibilityDescription: nil) {
                    stateImg.isTemplate = true
                    liveStatusLineItem?.image = stateImg
                }
            }
            liveUpdateActionItem?.title = visual.headline
            liveUpdateActionItem?.isEnabled = !isInstallingUpdateNow
            liveQuitItem?.isEnabled = !isInstallingUpdateNow
        } else {
            scheduleMenuRebuild()
        }
    }

    private func availableUpdateSummary() -> (version: String, tagName: String, releaseUrl: String?, releaseNotes: String?)? {
        if let release = latestReleaseInfo,
           isVersionNewer(release.version, than: config.currentVersion) {
            return (release.version, release.tagName, release.htmlUrl, release.body)
        }
        if let latest = updateCache?.latestVersion,
           isValidSemver(latest),
           isVersionNewer(latest, than: config.currentVersion) {
            let normalizedLatest = normalizeSemver(latest)
            let safeTag: String
            if let cachedTag = updateCache?.tagName?.trimmingCharacters(in: .whitespacesAndNewlines),
               isValidSemver(cachedTag),
               !cachedTag.contains("/"),
               !cachedTag.contains("\\"),
               normalizeSemver(cachedTag) == normalizedLatest {
                safeTag = cachedTag
            } else {
                safeTag = "v\(normalizedLatest)"
            }
            return (
                normalizedLatest,
                safeTag,
                updateCache?.releaseUrl,
                updateCache?.releaseNotes
            )
        }
        return nil
    }

    private func rebuildMenu() {
        let l10n = currentL10n()
        let visuals = computeStatusVisuals(l10n: l10n)
        updateStatusBarButton()

        menu.removeAllItems()
        liveStatusLineItem = nil
        liveUpdateActionItem = nil
        liveQuitItem = nil

        // 1. Live Status Header
        let statusLine = NSMenuItem(title: visuals.headline, action: nil, keyEquivalent: "")
        statusLine.isEnabled = false
        if let stateImg = NSImage(systemSymbolName: visuals.symbol, accessibilityDescription: nil) {
            stateImg.isTemplate = true
            statusLine.image = stateImg
        }
        menu.addItem(statusLine)
        liveStatusLineItem = statusLine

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
        syncItem.isEnabled = !busyAction && !isUpdateBusy
        menu.addItem(syncItem)

        // 4. Pause / Resume Auto-Sync
        let isPaused = isDaemonPaused()
        let pauseItem = NSMenuItem(
            title: isPaused ? l10n.resumeAutoSync : l10n.pauseAutoSync,
            action: #selector(handleTogglePause),
            keyEquivalent: "p"
        )
        pauseItem.target = self
        pauseItem.isEnabled = !busyAction && !isUpdateBusy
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

        // 6. Calm Dynamic Update Menu Item
        if let staged = stagedUpdate {
            let restartItem = NSMenuItem(
                title: l10n.menuRestartToUpdate(staged.release.version),
                action: #selector(handleRestartToUpdateFromMenu),
                keyEquivalent: "u"
            )
            restartItem.target = self
            restartItem.isEnabled = !isInstallingUpdateNow
            menu.addItem(restartItem)
            liveUpdateActionItem = restartItem
        } else if let phase = updatePhase {
            let phaseVisual = updatePhaseLabel(phase, l10n: l10n)
            let canFocusWindow = !isInstallingUpdateNow
            let progressItem = NSMenuItem(
                title: phaseVisual.headline,
                action: canFocusWindow ? #selector(handleFocusUpdateWindow) : nil,
                keyEquivalent: ""
            )
            progressItem.target = canFocusWindow ? self : nil
            progressItem.isEnabled = canFocusWindow
            menu.addItem(progressItem)
            liveUpdateActionItem = progressItem
        } else if let available = availableUpdateSummary(),
                  !updatePreferences.isVersionSkipped(available.version) {
            let updItem = NSMenuItem(
                title: l10n.updateAvailable(available.tagName),
                action: #selector(handleRunUpdate),
                keyEquivalent: "u"
            )
            updItem.target = self
            updItem.isEnabled = !isShowingUpdateAlert && !isUpdateBusy
            menu.addItem(updItem)
            liveUpdateActionItem = updItem
        } else {
            let checkItem = NSMenuItem(
                title: l10n.checkForUpdates,
                action: #selector(handleCheckForUpdates),
                keyEquivalent: ""
            )
            checkItem.target = self
            checkItem.isEnabled = !isShowingUpdateAlert && !isUpdateBusy
            menu.addItem(checkItem)
            liveUpdateActionItem = checkItem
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
            cliItem.isEnabled = !busyAction && !isUpdateBusy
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
        loginItem.isEnabled = !isUpdateBusy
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
        daemonActionItem.isEnabled = !busyAction && !isUpdateBusy
        menu.addItem(daemonActionItem)

        menu.addItem(NSMenuItem.separator())

        // 11. Calm Version Footer & Quit Huma
        let versionFooterItem = NSMenuItem(
            title: l10n.menuVersionFooter(config.currentVersion),
            action: nil,
            keyEquivalent: ""
        )
        versionFooterItem.isEnabled = false
        menu.addItem(versionFooterItem)

        let quitItem = NSMenuItem(
            title: l10n.quitApp,
            action: #selector(handleQuit),
            keyEquivalent: "q"
        )
        quitItem.target = self
        quitItem.isEnabled = !isInstallingUpdateNow
        menu.addItem(quitItem)
        liveQuitItem = quitItem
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
                    self.scheduleMenuRebuild()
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
                    self.scheduleMenuRebuild()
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
        openUpdateWindowAndCheck()
    }

    @objc private func handleFocusUpdateWindow() {
        let controller = ensureUpdateWindow()
        controller.update(state: updateWindowState, l10n: currentL10n(), preferences: updatePreferences)
        controller.showAndFocus()
    }

    @objc private func handleRestartToUpdateFromMenu() {
        guard let staged = stagedUpdate, !isInstallingUpdateNow else {
            openUpdateWindowAndCheck()
            return
        }
        // If daemon is actively syncing/uploading, show the Update Window with amber notice so user confirms consciously
        if isDaemonActivelySyncing() {
            let l10n = currentL10n()
            let notes = AppUpdater.extractLocalizedReleaseNotes(staged.release.body, locale: l10n.locale)
            presentUpdateWindow(state: .readyToRestart(
                staged: staged,
                currentVersion: config.currentVersion,
                localizedNotes: notes,
                daemonSyncing: true
            ))
            return
        }
        applyStagedUpdateAndExit(staged: staged, relaunch: true)
    }

    @objc private func handleRunUpdate() {
        if let staged = stagedUpdate {
            let l10n = currentL10n()
            let notes = AppUpdater.extractLocalizedReleaseNotes(staged.release.body, locale: l10n.locale)
            presentUpdateWindow(state: .readyToRestart(
                staged: staged,
                currentVersion: config.currentVersion,
                localizedNotes: notes,
                daemonSyncing: isDaemonActivelySyncing()
            ))
            return
        }
        guard !isUpdateBusy, !isShowingUpdateAlert else {
            handleFocusUpdateWindow()
            return
        }
        let l10n = currentL10n()

        if let release = latestReleaseInfo,
           isVersionNewer(release.version, than: config.currentVersion) {
            let notes = AppUpdater.extractLocalizedReleaseNotes(release.body, locale: l10n.locale)
            presentUpdateWindow(state: .available(
                currentVersion: config.currentVersion,
                version: release.version,
                tagName: release.tagName,
                assetSizeBytes: release.assetSize(for: AppUpdater.targetZipAssetName),
                releaseUrl: release.htmlUrl,
                localizedNotes: notes
            ))
            return
        }

        if let available = availableUpdateSummary() {
            let notes = available.releaseNotes.map {
                AppUpdater.extractLocalizedReleaseNotes($0, locale: l10n.locale)
            } ?? ""
            presentUpdateWindow(state: .available(
                currentVersion: config.currentVersion,
                version: available.version,
                tagName: available.tagName,
                assetSizeBytes: nil,
                releaseUrl: available.releaseUrl,
                localizedNotes: notes
            ))
            return
        }

        openUpdateWindowAndCheck()
    }

    // MARK: - Native Dedicated Update Window & Background Staging Flow

    private func openValidatedReleasesPage(_ candidateUrl: String?) {
        let fallback = URL(string: "https://github.com/langchou/huma/releases/latest")!
        let url = safeHttpsReleaseUrl(candidateUrl)
            ?? safeHttpsReleaseUrl(updater.releasesPageUrl().absoluteString)
            ?? fallback
        NSWorkspace.shared.open(url)
    }

    private func ensureUpdateWindow() -> UpdateWindowController {
        if let existing = updateWindowController {
            return existing
        }
        let controller = UpdateWindowController(
            currentVersion: config.currentVersion,
            l10n: currentL10n(),
            preferences: updatePreferences,
            initialState: updateWindowState,
            actions: UpdateWindowActions(
                onCheckAgain: { [weak self] in
                    self?.performUpdateCheck(interactive: true)
                },
                onDownloadAndInstall: { [weak self] in
                    self?.handleWindowDownloadRequested()
                },
                onRemindInThreeDays: { [weak self] in
                    self?.handleSnoozeUpdateForThreeDays()
                },
                onSkipVersion: { [weak self] ver in
                    self?.handleSkipUpdateVersion(ver)
                },
                onCancelDownload: { [weak self] in
                    self?.handleCancelActiveDownload()
                },
                onRestartToUpdate: { [weak self] in
                    guard let self = self, let staged = self.stagedUpdate else { return }
                    self.applyStagedUpdateAndExit(staged: staged, relaunch: true)
                },
                onInstallOnQuit: { [weak self] in
                    guard let self = self else { return }
                    self.scheduleMenuRebuild()
                },
                onOpenReleasePage: { [weak self] url in
                    self?.openValidatedReleasesPage(url)
                },
                onOpenApplications: {
                    NSWorkspace.shared.open(URL(fileURLWithPath: "/Applications"))
                },
                onRetry: { [weak self] in
                    self?.handleWindowRetryRequested()
                },
                onPreferencesChanged: { [weak self] newPrefs in
                    self?.handleUpdatePreferencesChanged(newPrefs)
                }
            )
        )
        updateWindowController = controller
        return controller
    }

    private func syncUpdateWindow(state: UpdateWindowState) {
        updateWindowState = state
        updateWindowController?.update(
            state: state,
            l10n: currentL10n(),
            preferences: updatePreferences
        )
    }

    private func presentUpdateWindow(state: UpdateWindowState) {
        let controller = ensureUpdateWindow()
        updateWindowState = state
        controller.update(state: state, l10n: currentL10n(), preferences: updatePreferences)
        controller.showAndFocus()
    }

    private func openUpdateWindowAndCheck() {
        if let staged = stagedUpdate {
            let l10n = currentL10n()
            let notes = AppUpdater.extractLocalizedReleaseNotes(staged.release.body, locale: l10n.locale)
            presentUpdateWindow(state: .readyToRestart(
                staged: staged,
                currentVersion: config.currentVersion,
                localizedNotes: notes,
                daemonSyncing: isDaemonActivelySyncing()
            ))
            return
        }
        if isUpdateBusy {
            ensureUpdateWindow().showAndFocus()
            return
        }
        presentUpdateWindow(state: .checking)
        performUpdateCheck(interactive: true)
    }

    private func handleSnoozeUpdateForThreeDays() {
        updatePreferences.snoozeForThreeDays()
        UpdatePreferencesStore.save(updatePreferences, configPath: config.configPath)
        scheduleMenuRebuild()
    }

    private func handleSkipUpdateVersion(_ version: String) {
        updatePreferences.skipVersion(version)
        UpdatePreferencesStore.save(updatePreferences, configPath: config.configPath)
        scheduleMenuRebuild()
    }

    private func handleCancelActiveDownload() {
        activeDownloadCancellation?.cancel()
    }

    private func handleWindowDownloadRequested() {
        if let staged = stagedUpdate {
            let l10n = currentL10n()
            let notes = AppUpdater.extractLocalizedReleaseNotes(staged.release.body, locale: l10n.locale)
            presentUpdateWindow(state: .readyToRestart(
                staged: staged,
                currentVersion: config.currentVersion,
                localizedNotes: notes,
                daemonSyncing: isDaemonActivelySyncing()
            ))
            return
        }
        if let release = latestReleaseInfo,
           isVersionNewer(release.version, than: config.currentVersion) {
            startStagingDownload(
                release: release,
                version: release.version,
                tagName: release.tagName,
                releaseUrl: release.htmlUrl,
                interactive: true
            )
            return
        }
        if let available = availableUpdateSummary() {
            startStagingDownload(
                release: nil,
                version: available.version,
                tagName: available.tagName,
                releaseUrl: available.releaseUrl,
                interactive: true
            )
            return
        }
        performUpdateCheck(interactive: true)
    }

    private func handleWindowRetryRequested() {
        if let release = latestReleaseInfo,
           isVersionNewer(release.version, than: config.currentVersion) {
            startStagingDownload(
                release: release,
                version: release.version,
                tagName: release.tagName,
                releaseUrl: release.htmlUrl,
                interactive: true
            )
        } else {
            performUpdateCheck(interactive: true)
        }
    }

    private func handleUpdatePreferencesChanged(_ newPrefs: UpdatePreferences) {
        updatePreferences = newPrefs
        UpdatePreferencesStore.save(newPrefs, configPath: config.configPath)
        scheduleAutomaticUpdateChecks()
        scheduleMenuRebuild()
    }

    private func performUpdateCheck(interactive: Bool) {
        if interactive && isShowingUpdateAlert {
            return
        }
        if !interactive && !updatePreferences.autoCheck {
            return
        }
        if let phase = updatePhase, phase != .checking {
            if case .readyToRestart = phase {
                // Already staged a ready update; allow interactive focus
                if interactive, let staged = stagedUpdate {
                    let l10n = currentL10n()
                    let notes = AppUpdater.extractLocalizedReleaseNotes(staged.release.body, locale: l10n.locale)
                    presentUpdateWindow(state: .readyToRestart(
                        staged: staged,
                        currentVersion: config.currentVersion,
                        localizedNotes: notes,
                        daemonSyncing: isDaemonActivelySyncing()
                    ))
                }
                return
            }
            if interactive {
                ensureUpdateWindow().showAndFocus()
            }
            return
        }

        if interactive {
            // Manual check explicitly overrides prior snooze/skip
            if updatePreferences.snoozedUntil != nil || updatePreferences.skippedVersion != nil {
                updatePreferences.clearSnoozeAndSkip()
                UpdatePreferencesStore.save(updatePreferences, configPath: config.configPath)
            }
        }

        if updateCheckInFlight {
            if interactive {
                promoteCheckToInteractive = true
                updatePhase = .checking
                presentUpdateWindow(state: .checking)
                scheduleMenuRebuild()
            }
            return
        }

        updateCheckInFlight = true
        promoteCheckToInteractive = interactive
        if interactive {
            updatePhase = .checking
            presentUpdateWindow(state: .checking)
            scheduleMenuRebuild()
        }

        let locale = currentL10n().locale
        let updater = self.updater
        let qos: DispatchQoS.QoSClass = interactive ? .userInitiated : .utility

        DispatchQueue.global(qos: qos).async { [weak self] in
            let outcome: Result<AppUpdateCheckResult, Error>
            do {
                let result = try updater.checkForUpdates(locale: locale, writeCache: true)
                outcome = .success(result)
            } catch {
                outcome = .failure(error)
            }

            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let self = self else { return }
                    let shouldPrompt = self.promoteCheckToInteractive
                    self.updateCheckInFlight = false
                    self.promoteCheckToInteractive = false
                    if self.updatePhase == .checking {
                        self.updatePhase = nil
                    }

                    switch outcome {
                    case .success(let checkResult):
                        self.latestReleaseInfo = checkResult.release
                        self.refreshLocalFiles()
                        self.scheduleMenuRebuild()

                        if checkResult.updateAvailable {
                            // If we already staged this exact version, surface readyToRestart
                            if let staged = self.stagedUpdate,
                               normalizeSemver(staged.release.version) == normalizeSemver(checkResult.release.version) {
                                self.updatePhase = .readyToRestart(staged)
                                self.scheduleMenuRebuild()
                                if shouldPrompt {
                                    let l10n = self.currentL10n()
                                    let notes = AppUpdater.extractLocalizedReleaseNotes(staged.release.body, locale: l10n.locale)
                                    self.presentUpdateWindow(state: .readyToRestart(
                                        staged: staged,
                                        currentVersion: self.config.currentVersion,
                                        localizedNotes: notes,
                                        daemonSyncing: self.isDaemonActivelySyncing()
                                    ))
                                }
                                return
                            }

                            if shouldPrompt {
                                let l10n = self.currentL10n()
                                let notes = AppUpdater.extractLocalizedReleaseNotes(
                                    checkResult.release.body,
                                    locale: l10n.locale
                                )
                                self.presentUpdateWindow(state: .available(
                                    currentVersion: self.config.currentVersion,
                                    version: checkResult.release.version,
                                    tagName: checkResult.release.tagName,
                                    assetSizeBytes: checkResult.release.assetSize(for: AppUpdater.targetZipAssetName),
                                    releaseUrl: checkResult.release.htmlUrl,
                                    localizedNotes: notes
                                ))
                            } else if self.updatePreferences.autoDownload,
                                      self.updatePreferences.shouldAutoDownloadOrNotify(version: checkResult.release.version),
                                      case .success = AppUpdater.validateTargetBundleUpdatable(Bundle.main.bundleURL) {
                                // Calm background staging -> readyToRestart without interrupting user
                                self.startStagingDownload(
                                    release: checkResult.release,
                                    version: checkResult.release.version,
                                    tagName: checkResult.release.tagName,
                                    releaseUrl: checkResult.release.htmlUrl,
                                    interactive: false
                                )
                            }
                        } else if shouldPrompt {
                            self.presentUpdateWindow(state: .upToDate(
                                currentVersion: checkResult.currentVersion,
                                checkedAt: self.updateCache?.checkedAt
                            ))
                        }

                    case .failure(let err):
                        self.scheduleMenuRebuild()
                        if shouldPrompt {
                            let l10n = self.currentL10n()
                            let detail: String
                            if let updateErr = err as? AppUpdateError {
                                detail = updateErr.localizedDescription(for: l10n.locale)
                            } else {
                                detail = err.localizedDescription
                            }
                            self.presentUpdateWindow(state: .error(
                                message: detail,
                                releaseUrl: self.updateCache?.releaseUrl
                            ))
                        }
                    }
                }
            }
        }
    }

    private func startStagingDownload(
        release: AppUpdateReleaseInfo?,
        version: String,
        tagName: String,
        releaseUrl: String?,
        interactive: Bool
    ) {
        guard !isUpdateBusy else {
            if interactive {
                ensureUpdateWindow().showAndFocus()
            }
            return
        }

        let targetBundleURL = Bundle.main.bundleURL
        if case .failure(let locationErr) = AppUpdater.validateTargetBundleUpdatable(targetBundleURL) {
            if interactive {
                let l10n = currentL10n()
                if case .notUpdatableInPlace(let reason) = locationErr {
                    presentUpdateWindow(state: .stuck(
                        reason: reason,
                        detail: locationErr.localizedDescription(for: l10n.locale),
                        releaseUrl: releaseUrl
                    ))
                } else {
                    presentUpdateWindow(state: .error(
                        message: locationErr.localizedDescription(for: l10n.locale),
                        releaseUrl: releaseUrl
                    ))
                }
            }
            return
        }

        let initialSnap = DownloadProgressSnapshot(
            version: version,
            bytesDownloaded: 0,
            totalBytes: release?.assetSize(for: AppUpdater.targetZipAssetName),
            bytesPerSecond: 0,
            attempt: 1,
            maxAttempts: updater.updaterEnv.retryBackoffSeconds.count + 1
        )
        let cancelToken = UpdateCancellationToken()
        activeDownloadCancellation = cancelToken
        updatePhase = .downloading(initialSnap)
        if interactive || updateWindowController?.window?.isVisible == true {
            syncUpdateWindow(state: .downloading(initialSnap, releaseUrl: releaseUrl))
            if interactive {
                ensureUpdateWindow().showAndFocus()
            }
        }
        scheduleMenuRebuild()

        let updater = self.updater
        let currentVersion = config.currentVersion
        let mirrorOverride = updatePreferences.mirror

        DispatchQueue.global(qos: interactive ? .userInitiated : .utility).async { [weak self] in
            do {
                let resolvedRelease: AppUpdateReleaseInfo
                if let existing = release, !existing.assets.isEmpty {
                    resolvedRelease = existing
                } else {
                    resolvedRelease = try updater.fetchRelease(tag: tagName)
                }

                // Prevent version mismatch or downgrade via manipulated cache/tag metadata
                try AppUpdater.validateReleaseUpgradeTarget(
                    resolved: resolvedRelease,
                    expectedVersion: version,
                    currentVersion: currentVersion
                )

                let staged = try updater.stageAndVerifyUpdate(
                    release: resolvedRelease,
                    targetBundleURL: targetBundleURL,
                    mirrorUrl: mirrorOverride,
                    cancellationToken: cancelToken
                ) { phase in
                    DispatchQueue.main.async {
                        MainActor.assumeIsolated {
                            guard let self = self else { return }
                            self.updatePhase = phase
                            self.updateLiveProgressUI()
                            switch phase {
                            case .downloading(let snap):
                                self.syncUpdateWindow(state: .downloading(snap, releaseUrl: resolvedRelease.htmlUrl))
                            case .reconnecting(let snap):
                                self.syncUpdateWindow(state: .reconnecting(snap, releaseUrl: resolvedRelease.htmlUrl))
                            case .verifying(let ver):
                                self.syncUpdateWindow(state: .verifying(version: ver, releaseUrl: resolvedRelease.htmlUrl))
                            case .unpacking(let ver):
                                self.syncUpdateWindow(state: .unpacking(version: ver, releaseUrl: resolvedRelease.htmlUrl))
                            default:
                                break
                            }
                        }
                    }
                }

                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        guard let self = self else { return }
                        self.activeDownloadCancellation = nil
                        self.latestReleaseInfo = staged.release
                        self.stagedUpdate = staged
                        self.updatePhase = .readyToRestart(staged)
                        self.scheduleMenuRebuild()

                        let l10n = self.currentL10n()
                        let notes = AppUpdater.extractLocalizedReleaseNotes(staged.release.body, locale: l10n.locale)
                        let readyState = UpdateWindowState.readyToRestart(
                            staged: staged,
                            currentVersion: self.config.currentVersion,
                            localizedNotes: notes,
                            daemonSyncing: self.isDaemonActivelySyncing()
                        )
                        if interactive || self.updateWindowController?.window?.isVisible == true {
                            self.syncUpdateWindow(state: readyState)
                            if interactive {
                                self.ensureUpdateWindow().showAndFocus()
                            }
                        } else {
                            self.updateWindowState = readyState
                        }
                    }
                }
            } catch {
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        guard let self = self else { return }
                        self.activeDownloadCancellation = nil
                        self.updatePhase = nil
                        self.scheduleMenuRebuild()

                        if let updateErr = error as? AppUpdateError, updateErr == .cancelled {
                            let l10n = self.currentL10n()
                            let notes = release.map { AppUpdater.extractLocalizedReleaseNotes($0.body, locale: l10n.locale) }
                                ?? (self.updateCache?.releaseNotes.map { AppUpdater.extractLocalizedReleaseNotes($0, locale: l10n.locale) } ?? "")
                            self.syncUpdateWindow(state: .available(
                                currentVersion: self.config.currentVersion,
                                version: version,
                                tagName: tagName,
                                assetSizeBytes: release?.assetSize(for: AppUpdater.targetZipAssetName),
                                releaseUrl: releaseUrl,
                                localizedNotes: notes
                            ))
                            return
                        }

                        if interactive || self.updateWindowController?.window?.isVisible == true {
                            let l10n = self.currentL10n()
                            let detail: String
                            if let updateErr = error as? AppUpdateError {
                                detail = updateErr.localizedDescription(for: l10n.locale)
                            } else {
                                detail = error.localizedDescription
                            }
                            self.presentUpdateWindow(state: .error(
                                message: detail,
                                releaseUrl: releaseUrl
                            ))
                        }
                    }
                }
            }
        }
    }

    private func applyStagedUpdateAndExit(staged: StagedAppUpdate, relaunch: Bool) {
        guard !isInstallingUpdateNow else { return }
        updatePhase = .installing(version: staged.release.version)
        updateLiveProgressUI()

        let updater = self.updater
        let currentPid = ProcessInfo.processInfo.processIdentifier
        let relaunchLog = config.relaunchLogPath

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            // Best-effort sync ~/.local/bin/huma if already installed
            _ = updater.syncInstalledCliBestEffort(stagedAppPath: staged.stagedAppPath)

            // Stop running daemon cleanly WITHOUT setting daemonUserStoppedDefaultsKey
            // so the relaunched new Huma.app immediately starts the updated daemon.
            let stoppedDaemon = updater.stopRunningDaemonForUpdateHandoff()

            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let self = self else {
                        if stoppedDaemon && relaunch {
                            updater.restartDaemonBestEffort()
                        }
                        return
                    }

                    let defaults = UserDefaults.standard
                    defaults.set(staged.release.version, forKey: AppConfig.justUpdatedToVersionDefaultsKey)
                    defaults.synchronize()

                    do {
                        _ = try AppUpdater.spawnAtomicSwapHelper(
                            currentPid: currentPid,
                            targetAppPath: staged.targetAppPath,
                            stagedAppPath: staged.stagedAppPath,
                            stagingRootPath: staged.stagingRootPath,
                            relaunchLogPath: relaunchLog,
                            relaunch: relaunch
                        )
                        NSApplication.shared.terminate(nil)
                    } catch {
                        defaults.removeObject(forKey: AppConfig.justUpdatedToVersionDefaultsKey)
                        defaults.synchronize()
                        if stoppedDaemon && relaunch {
                            updater.restartDaemonBestEffort()
                        }
                        if !relaunch {
                            // User requested Quit: terminate cleanly even if quit-time swap failed
                            NSApplication.shared.terminate(nil)
                            return
                        }
                        self.updatePhase = .readyToRestart(staged)
                        self.scheduleMenuRebuild()
                        let l10n = self.currentL10n()
                        let detail = (error as? AppUpdateError)?.localizedDescription(for: l10n.locale)
                            ?? error.localizedDescription
                        self.presentUpdateWindow(state: .error(
                            message: detail,
                            releaseUrl: staged.release.htmlUrl
                        ))
                    }
                }
            }
        }
    }

    @objc private func handleToggleAutostart() {
        guard !isUpdateBusy else { return }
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
        // Never abort an in-flight swap handoff (e.g. while stopRunningDaemonForUpdateHandoff is running)
        if isInstallingUpdateNow {
            return
        }
        // Quit-time silent install: if a verified update is already staged, swap it without relaunching
        // so the next launch starts directly on the new version.
        if let staged = stagedUpdate {
            applyStagedUpdateAndExit(staged: staged, relaunch: false)
            return
        }
        NSApplication.shared.terminate(nil)
    }
}

// MARK: - Headless Self-Update CLI Mode

private struct SelfUpdateCheckCliOutput: Encodable {
    let currentVersion: String
    let latestVersion: String
    let tagName: String
    let updateAvailable: Bool
    let releaseUrl: String
    let localizedNotes: String
    let highlights: [String]
    let assetName: String
    let cachePath: String
}

private struct SelfUpdateSwapCliOutput: Encodable {
    let targetAppPath: String
    let stagedAppPath: String
    let stagingRootPath: String
    let version: String
    let tagName: String
    let assetName: String
    let sha256: String
    let cliSynced: Bool
    let relaunch: Bool
}

private func printCliJson<T: Encodable>(_ value: T) {
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
    if let data = try? encoder.encode(value),
       let text = String(data: data, encoding: .utf8) {
        print(text)
        fflush(stdout)
    }
}

private func runHeadlessSelfUpdateModeIfRequested() -> Int32? {
    let args = CommandLine.arguments

    func flagValue(_ name: String) -> String? {
        guard let idx = args.firstIndex(of: name), idx + 1 < args.count else { return nil }
        return args[idx + 1]
    }

    if args.contains("--self-update-check") {
        let config = AppConfig.parse()
        let humaConfig = decodeJsonFile(config.configPath, as: HumaConfigModel.self)
        let locale = AppLocale.detect(configLanguage: humaConfig?.language)
        let updater = AppUpdater(config: config)
        do {
            let result = try updater.checkForUpdates(locale: locale, writeCache: true)
            let output = SelfUpdateCheckCliOutput(
                currentVersion: result.currentVersion,
                latestVersion: result.release.version,
                tagName: result.release.tagName,
                updateAvailable: result.updateAvailable,
                releaseUrl: result.release.htmlUrl,
                localizedNotes: result.localizedNotes,
                highlights: result.highlights,
                assetName: AppUpdater.targetZipAssetName,
                cachePath: config.updateCachePath
            )
            printCliJson(output)
            return 0
        } catch let err as AppUpdateError {
            fputs("ERROR: \(err.localizedDescription(for: locale))\n", stderr)
            fflush(stderr)
            return 1
        } catch {
            fputs("ERROR: \(error.localizedDescription)\n", stderr)
            fflush(stderr)
            return 1
        }
    }

    if args.contains("--self-update-cleanup-retired") {
        guard let targetAppPath = flagValue("--self-update-cleanup-retired"),
              !targetAppPath.isEmpty else {
            fputs("ERROR: --self-update-cleanup-retired requires a target .app bundle path\n", stderr)
            fflush(stderr)
            return 2
        }
        let removed = AppUpdater.cleanupRetiredBundles(forBundleURL: URL(fileURLWithPath: targetAppPath))
        print("{\"removed\":\(removed)}")
        fflush(stdout)
        return 0
    }

    if args.contains("--self-update-stage-and-swap") {
        guard let targetAppPath = flagValue("--self-update-stage-and-swap"),
              !targetAppPath.isEmpty else {
            fputs("ERROR: --self-update-stage-and-swap requires a target .app bundle path\n", stderr)
            fflush(stderr)
            return 2
        }
        let noRelaunch = args.contains("--no-relaunch")
        let localCliPath = flagValue("--local-cli-path")
        let explicitTag = flagValue("--tag")
        let config = AppConfig.parse()
        let humaConfig = decodeJsonFile(config.configPath, as: HumaConfigModel.self)
        let locale = AppLocale.detect(configLanguage: humaConfig?.language)
        let updater = AppUpdater(config: config)

        do {
            let release = try updater.fetchRelease(tag: explicitTag)
            try AppUpdater.validateReleaseUpgradeTarget(
                resolved: release,
                expectedVersion: explicitTag.map { normalizeSemver($0) } ?? release.version,
                currentVersion: config.currentVersion
            )
            let staged = try updater.stageAndVerifyUpdate(
                release: release,
                targetBundleURL: URL(fileURLWithPath: targetAppPath)
            ) { _ in }

            let cliSynced = updater.syncInstalledCliBestEffort(
                stagedAppPath: staged.stagedAppPath,
                localCliPath: localCliPath
            )
            let stoppedDaemon = updater.stopRunningDaemonForUpdateHandoff()

            do {
                _ = try AppUpdater.spawnAtomicSwapHelper(
                    currentPid: ProcessInfo.processInfo.processIdentifier,
                    targetAppPath: staged.targetAppPath,
                    stagedAppPath: staged.stagedAppPath,
                    stagingRootPath: staged.stagingRootPath,
                    relaunchLogPath: config.relaunchLogPath,
                    relaunch: !noRelaunch
                )
            } catch {
                if stoppedDaemon {
                    updater.restartDaemonBestEffort()
                }
                throw error
            }

            let output = SelfUpdateSwapCliOutput(
                targetAppPath: staged.targetAppPath,
                stagedAppPath: staged.stagedAppPath,
                stagingRootPath: staged.stagingRootPath,
                version: staged.release.version,
                tagName: staged.release.tagName,
                assetName: staged.assetName,
                sha256: staged.sha256,
                cliSynced: cliSynced,
                relaunch: !noRelaunch
            )
            printCliJson(output)
            return 0
        } catch let err as AppUpdateError {
            fputs("ERROR: \(err.localizedDescription(for: locale))\n", stderr)
            fflush(stderr)
            return 1
        } catch {
            fputs("ERROR: \(error.localizedDescription)\n", stderr)
            fflush(stderr)
            return 1
        }
    }

    return nil
}

// MARK: - Entrypoint

MainActor.assumeIsolated {
    if let cliExitCode = runHeadlessSelfUpdateModeIfRequested() {
        exit(cliExitCode)
    }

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
