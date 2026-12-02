import CryptoKit
import Darwin
import Foundation

// MARK: - Update Models & Preferences

struct AppUpdateReleaseAsset: Codable, Sendable, Equatable {
    let name: String
    let browserDownloadUrl: String
    let size: Int64
    let contentType: String
}

struct AppUpdateReleaseInfo: Sendable, Equatable {
    let tagName: String
    let version: String
    let name: String
    let body: String
    let publishedAt: String?
    let htmlUrl: String
    let prerelease: Bool
    let assets: [AppUpdateReleaseAsset]
    let manifestAssetSha256: [String: String]
    let checksumsFile: String?

    init(
        tagName: String,
        version: String,
        name: String,
        body: String,
        publishedAt: String?,
        htmlUrl: String,
        prerelease: Bool,
        assets: [AppUpdateReleaseAsset],
        manifestAssetSha256: [String: String] = [:],
        checksumsFile: String? = nil
    ) {
        self.tagName = tagName
        self.version = version
        self.name = name
        self.body = body
        self.publishedAt = publishedAt
        self.htmlUrl = htmlUrl
        self.prerelease = prerelease
        self.assets = assets
        self.manifestAssetSha256 = manifestAssetSha256
        self.checksumsFile = checksumsFile
    }

    func assetSize(for name: String) -> Int64? {
        guard let asset = assets.first(where: { $0.name == name }), asset.size > 0 else {
            return nil
        }
        return asset.size
    }
}

struct AppUpdateCheckResult: Sendable, Equatable {
    let currentVersion: String
    let release: AppUpdateReleaseInfo
    let updateAvailable: Bool
    let localizedNotes: String
    let highlights: [String]
}

struct DownloadProgressSnapshot: Sendable, Equatable {
    let version: String
    let bytesDownloaded: Int64
    let totalBytes: Int64?
    let bytesPerSecond: Double
    let attempt: Int
    let maxAttempts: Int

    var fractionCompleted: Double? {
        guard let total = totalBytes, total > 0 else { return nil }
        return min(1.0, max(0.0, Double(bytesDownloaded) / Double(total)))
    }

    var percent: Int? {
        fractionCompleted.map { Int(($0 * 100.0).rounded()) }
    }
}

enum AppUpdateProgressPhase: Sendable, Equatable {
    case checking
    case downloading(DownloadProgressSnapshot)
    case reconnecting(DownloadProgressSnapshot)
    case verifying(version: String)
    case unpacking(version: String)
    case readyToRestart(StagedAppUpdate)
    case installing(version: String)
}

struct StagedAppUpdate: Sendable, Equatable {
    let release: AppUpdateReleaseInfo
    let targetAppPath: String
    let stagedAppPath: String
    let stagingRootPath: String
    let assetName: String
    let sha256: String
}

enum InPlaceRejectionReason: Sendable, Equatable {
    case notAppBundle(String)
    case mountedVolume(String)
    case appTranslocated(String)
    case symlinkTarget(String)
    case notWritable(String)
}

enum AppUpdateError: Error, LocalizedError, Sendable, Equatable {
    case invalidRepository(String)
    case insecureUrl(String)
    case tooManyRedirects(String)
    case protocolDowngrade(from: String, to: String)
    case httpError(statusCode: Int, detail: String, url: String)
    case invalidMetadata(String)
    case networkError(String)
    case cancelled
    case missingArchAsset(String)
    case missingChecksumFile(String)
    case missingChecksumEntry(assetName: String)
    case checksumMismatch(expected: String, actual: String)
    case emptyDownload(String)
    case stagingError(String)
    case extractionFailed(String)
    case invalidStagedBundle(String)
    case signatureVerificationFailed(String)
    case notUpdatableInPlace(InPlaceRejectionReason)
    case swapLaunchFailed(String)

    var errorDescription: String? {
        localizedDescription(for: .en)
    }

    func localizedDescription(for locale: AppLocale) -> String {
        let isZh = (locale == .zhCN)
        switch self {
        case .invalidRepository(let repo):
            return isZh
                ? "无效的 GitHub 仓库名：\(repo)"
                : "Invalid GitHub repository: \(repo)"
        case .insecureUrl(let detail):
            return isZh
                ? "拒绝访问不安全的更新地址：\(detail)"
                : "Refusing insecure update URL: \(detail)"
        case .tooManyRedirects(let label):
            return isZh
                ? "请求更新资源（\(label)）时重定向次数过多（超过 5 次）。"
                : "Too many redirects while fetching \(label) (exceeded limit of 5)."
        case .protocolDowngrade(let from, let to):
            return isZh
                ? "拒绝 HTTPS 到 HTTP 的协议降级重定向：\(from) -> \(to)"
                : "Refusing HTTPS to HTTP protocol downgrade redirect: \(from) -> \(to)"
        case .httpError(let statusCode, let detail, _):
            let suffix = detail.isEmpty ? "" : " (\(detail))"
            if statusCode == 403 || statusCode == 429 {
                return isZh
                    ? "GitHub API 访问受限或触发频率限制 (HTTP \(statusCode))\(suffix)。请稍后重试。"
                    : "GitHub API rate limit or access error (HTTP \(statusCode))\(suffix). Please try again later."
            }
            if statusCode == 404 {
                return isZh
                    ? "未找到已发布的版本信息 (HTTP 404)\(suffix)。"
                    : "No published release found (HTTP 404)\(suffix)."
            }
            return isZh
                ? "服务器返回错误 HTTP \(statusCode)\(suffix)。"
                : "Server returned HTTP \(statusCode)\(suffix)."
        case .invalidMetadata(let detail):
            return isZh
                ? "版本元数据无效：\(detail)"
                : "Invalid release metadata: \(detail)"
        case .networkError(let detail):
            return isZh
                ? "网络请求失败：\(detail)"
                : "Network request failed: \(detail)"
        case .cancelled:
            return isZh
                ? "已取消更新下载。"
                : "Update download was cancelled."
        case .missingArchAsset(let assetName):
            return isZh
                ? "该发布版本缺少当前架构的安装包：\(assetName)。"
                : "Release does not contain the installer archive for this Mac: \(assetName)."
        case .missingChecksumFile(let filename):
            return isZh
                ? "该发布版本缺少校验文件 \(filename)，已中止更新以确保安全。"
                : "Release is missing required checksum manifest \(filename); update aborted."
        case .missingChecksumEntry(let assetName):
            return isZh
                ? "校验文件中未找到 \(assetName) 的 SHA-256 记录，已中止更新。"
                : "Checksum manifest does not contain an entry for \(assetName); update aborted."
        case .checksumMismatch(let expected, let actual):
            return isZh
                ? "安装包 SHA-256 校验失败（期望 \(expected.prefix(12))…，实际 \(actual.prefix(12))…），已中止更新。"
                : "Installer SHA-256 checksum mismatch (expected \(expected.prefix(12))…, got \(actual.prefix(12))…); update aborted."
        case .emptyDownload(let label):
            return isZh
                ? "下载的\(label)为空文件。"
                : "Downloaded \(label) is empty (0 bytes)."
        case .stagingError(let detail):
            return isZh
                ? "无法准备更新临时目录：\(detail)"
                : "Failed to prepare temporary update staging directory: \(detail)"
        case .extractionFailed(let detail):
            return isZh
                ? "解压更新包失败：\(detail)"
                : "Failed to extract update archive: \(detail)"
        case .invalidStagedBundle(let detail):
            return isZh
                ? "更新包完整性校验未通过：\(detail)"
                : "Downloaded app bundle failed validation: \(detail)"
        case .signatureVerificationFailed(let detail):
            return isZh
                ? "更新包代码签名校验失败：\(detail)"
                : "Downloaded app bundle failed code signature verification: \(detail)"
        case .notUpdatableInPlace(let reason):
            switch reason {
            case .mountedVolume:
                return isZh
                    ? "Huma 当前正在磁盘映像（/Volumes）中运行，无法原地更新。请先将 Huma.app 拖入「应用程序」(/Applications) 后重新启动，或前往 GitHub Releases 下载最新版本。"
                    : "Huma is currently running from a mounted volume (/Volumes) and cannot update in place. Drag Huma.app into /Applications and relaunch it, or download the latest release from GitHub."
            case .appTranslocated:
                return isZh
                    ? "Huma 正处于系统安全隔离路径（App Translocation）下运行，无法原地更新。请将 Huma.app 移至「应用程序」(/Applications) 后重新打开。"
                    : "Huma is running from a macOS App Translocation path and cannot update in place. Move Huma.app into /Applications and relaunch it."
            case .notAppBundle:
                return isZh
                    ? "当前进程未从标准 Huma.app 应用包启动，无法执行应用内自动更新。请使用 /Applications/Huma.app 或前往 GitHub Releases 下载。"
                    : "Huma is not running from a standard .app bundle and cannot self-update in place. Launch /Applications/Huma.app or download from GitHub Releases."
            case .symlinkTarget(let path):
                return isZh
                    ? "当前应用路径为符号链接（\(path)），出于安全原因已拒绝原地覆盖。"
                    : "Refusing to update symlinked application path in place: \(path)."
            case .notWritable(let dir):
                return isZh
                    ? "当前应用所在目录不可写（\(dir)）。请将 Huma.app 移至有写入权限的「应用程序」目录后重试，或从 GitHub Releases 手动下载。"
                    : "The application directory is not writable (\(dir)). Move Huma.app to a writable /Applications folder or download the update from GitHub Releases."
            }
        case .swapLaunchFailed(let detail):
            return isZh
                ? "无法启动更新安装助手：\(detail)"
                : "Failed to launch update swap helper: \(detail)"
        }
    }
}

struct UpdatePreferences: Sendable, Equatable {
    static let validIntervals = [1, 6, 24]
    static let defaultIntervalHours = 6

    var autoCheck: Bool
    var checkIntervalHours: Int
    var autoDownload: Bool
    var mirror: String?
    var proxy: String?
    var snoozedUntil: String?
    var skippedVersion: String?

    init(
        autoCheck: Bool = true,
        checkIntervalHours: Int = UpdatePreferences.defaultIntervalHours,
        autoDownload: Bool = true,
        mirror: String? = nil,
        proxy: String? = nil,
        snoozedUntil: String? = nil,
        skippedVersion: String? = nil
    ) {
        self.autoCheck = autoCheck
        self.checkIntervalHours = Self.validIntervals.contains(checkIntervalHours)
            ? checkIntervalHours
            : Self.defaultIntervalHours
        self.autoDownload = autoDownload
        self.mirror = mirror
        self.proxy = proxy
        self.snoozedUntil = snoozedUntil
        self.skippedVersion = skippedVersion
    }

    var checkIntervalSeconds: TimeInterval {
        TimeInterval(checkIntervalHours * 3600)
    }

    func isSnoozed(now: Date = Date()) -> Bool {
        guard let raw = snoozedUntil?.trimmingCharacters(in: .whitespacesAndNewlines),
              !raw.isEmpty,
              let date = AppUpdater.parseIso8601Date(raw) else {
            return false
        }
        return date > now
    }

    func isVersionSkipped(_ version: String) -> Bool {
        guard let skipped = skippedVersion?.trimmingCharacters(in: .whitespacesAndNewlines),
              !skipped.isEmpty,
              isValidSemver(skipped),
              isValidSemver(version) else {
            return false
        }
        return normalizeSemver(skipped) == normalizeSemver(version)
    }

    func shouldAutoDownloadOrNotify(version: String, now: Date = Date()) -> Bool {
        if isVersionSkipped(version) { return false }
        if isSnoozed(now: now) { return false }
        return true
    }

    mutating func snoozeForThreeDays(now: Date = Date()) {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime]
        snoozedUntil = formatter.string(from: now.addingTimeInterval(3 * 24 * 3600))
    }

    mutating func skipVersion(_ version: String) {
        if isValidSemver(version) {
            skippedVersion = normalizeSemver(version)
        }
    }

    mutating func clearSnoozeAndSkip() {
        snoozedUntil = nil
        skippedVersion = nil
    }
}

enum UpdatePreferencesStore {
    private static let keyAutoCheck = "huma.update.autoCheck"
    private static let keyIntervalHours = "huma.update.checkIntervalHours"
    private static let keyAutoDownload = "huma.update.autoDownload"
    private static let keyMirror = "huma.update.mirror"
    private static let keySnoozedUntil = "huma.update.snoozedUntil"
    private static let keySkippedVersion = "huma.update.skippedVersion"

    static func load(
        configPath: String,
        defaults: UserDefaults = .standard
    ) -> UpdatePreferences {
        var prefs = UpdatePreferences()

        // 1. Seed from UserDefaults fallback
        if defaults.object(forKey: keyAutoCheck) != nil {
            prefs.autoCheck = defaults.bool(forKey: keyAutoCheck)
        }
        let udInterval = defaults.integer(forKey: keyIntervalHours)
        if UpdatePreferences.validIntervals.contains(udInterval) {
            prefs.checkIntervalHours = udInterval
        }
        if defaults.object(forKey: keyAutoDownload) != nil {
            prefs.autoDownload = defaults.bool(forKey: keyAutoDownload)
        }
        if let udMirror = defaults.string(forKey: keyMirror)?.trimmingCharacters(in: .whitespacesAndNewlines),
           !udMirror.isEmpty {
            prefs.mirror = udMirror
        }
        if let udSnooze = defaults.string(forKey: keySnoozedUntil)?.trimmingCharacters(in: .whitespacesAndNewlines),
           !udSnooze.isEmpty {
            prefs.snoozedUntil = udSnooze
        }
        if let udSkipped = defaults.string(forKey: keySkippedVersion)?.trimmingCharacters(in: .whitespacesAndNewlines),
           !udSkipped.isEmpty {
            prefs.skippedVersion = udSkipped
        }

        // 2. Overlay from ~/.huma/config.json optional "update" object (source of truth when present)
        var st = stat()
        if lstat(configPath, &st) == 0,
           (st.st_mode & S_IFMT) == S_IFREG,
           let data = try? Data(contentsOf: URL(fileURLWithPath: configPath)),
           let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let updateObj = root["update"] as? [String: Any] {
            if let v = updateObj["autoCheck"] as? Bool {
                prefs.autoCheck = v
            }
            if let v = updateObj["checkIntervalHours"] as? Int,
               UpdatePreferences.validIntervals.contains(v) {
                prefs.checkIntervalHours = v
            } else if let v = updateObj["checkIntervalHours"] as? Double,
                      UpdatePreferences.validIntervals.contains(Int(v)) {
                prefs.checkIntervalHours = Int(v)
            }
            if let v = updateObj["autoDownload"] as? Bool {
                prefs.autoDownload = v
            }
            if let rawMirror = updateObj["mirror"] as? String {
                let trimmed = rawMirror.trimmingCharacters(in: .whitespacesAndNewlines)
                prefs.mirror = trimmed.isEmpty ? nil : trimmed
            } else if updateObj.keys.contains("mirror") {
                prefs.mirror = nil
            }
            if let rawProxy = updateObj["proxy"] as? String {
                let trimmed = rawProxy.trimmingCharacters(in: .whitespacesAndNewlines)
                prefs.proxy = trimmed.isEmpty ? nil : trimmed
            }
            if let rawSnooze = updateObj["snoozedUntil"] as? String {
                let trimmed = rawSnooze.trimmingCharacters(in: .whitespacesAndNewlines)
                prefs.snoozedUntil = trimmed.isEmpty ? nil : trimmed
            } else if updateObj.keys.contains("snoozedUntil") {
                prefs.snoozedUntil = nil
            }
            if let rawSkipped = updateObj["skippedVersion"] as? String {
                let trimmed = rawSkipped.trimmingCharacters(in: .whitespacesAndNewlines)
                prefs.skippedVersion = trimmed.isEmpty ? nil : trimmed
            } else if updateObj.keys.contains("skippedVersion") {
                prefs.skippedVersion = nil
            }
        }

        return prefs
    }

    static func save(
        _ prefs: UpdatePreferences,
        configPath: String,
        defaults: UserDefaults = .standard
    ) {
        // Always mirror into UserDefaults
        defaults.set(prefs.autoCheck, forKey: keyAutoCheck)
        defaults.set(prefs.checkIntervalHours, forKey: keyIntervalHours)
        defaults.set(prefs.autoDownload, forKey: keyAutoDownload)
        if let mirror = prefs.mirror, !mirror.isEmpty {
            defaults.set(mirror, forKey: keyMirror)
        } else {
            defaults.removeObject(forKey: keyMirror)
        }
        if let snooze = prefs.snoozedUntil, !snooze.isEmpty {
            defaults.set(snooze, forKey: keySnoozedUntil)
        } else {
            defaults.removeObject(forKey: keySnoozedUntil)
        }
        if let skipped = prefs.skippedVersion, !skipped.isEmpty {
            defaults.set(skipped, forKey: keySkippedVersion)
        } else {
            defaults.removeObject(forKey: keySkippedVersion)
        }
        defaults.synchronize()

        // Only update ~/.huma/config.json if it already exists as a real regular JSON object file
        // (never clobber unrelated keys, and never synthesize a partial config.json before `huma init`).
        var st = stat()
        guard lstat(configPath, &st) == 0,
              (st.st_mode & S_IFMT) == S_IFREG,
              let data = try? Data(contentsOf: URL(fileURLWithPath: configPath)),
              var root = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return
        }

        var updateObj = (root["update"] as? [String: Any]) ?? [:]
        updateObj["autoCheck"] = prefs.autoCheck
        updateObj["checkIntervalHours"] = prefs.checkIntervalHours
        updateObj["autoDownload"] = prefs.autoDownload
        if let mirror = prefs.mirror, !mirror.isEmpty {
            updateObj["mirror"] = mirror
        } else {
            updateObj.removeValue(forKey: "mirror")
        }
        if let proxy = prefs.proxy, !proxy.isEmpty {
            updateObj["proxy"] = proxy
        }
        if let snooze = prefs.snoozedUntil, !snooze.isEmpty {
            updateObj["snoozedUntil"] = snooze
        } else {
            updateObj.removeValue(forKey: "snoozedUntil")
        }
        if let skipped = prefs.skippedVersion, !skipped.isEmpty {
            updateObj["skippedVersion"] = skipped
        } else {
            updateObj.removeValue(forKey: "skippedVersion")
        }
        root["update"] = updateObj

        guard JSONSerialization.isValidJSONObject(root),
              var serialized = try? JSONSerialization.data(
                  withJSONObject: root,
                  options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
              ) else {
            return
        }
        serialized.append(0x0A)

        let parentDir = (configPath as NSString).deletingLastPathComponent
        let tmpName = ".config.tmp.\(ProcessInfo.processInfo.processIdentifier).\(UUID().uuidString)"
        let tmpPath = (parentDir as NSString).appendingPathComponent(tmpName)
        let fd = open(tmpPath, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, 0o600)
        guard fd >= 0 else { return }

        var succeeded = false
        defer {
            close(fd)
            if !succeeded {
                unlink(tmpPath)
            }
        }

        let wroteAll: Bool = serialized.withUnsafeBytes { rawBuf in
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
        if wroteAll, fchmod(fd, 0o600) == 0, rename(tmpPath, configPath) == 0 {
            succeeded = true
        }
    }
}

struct AppUpdateCheckCachePayload: Encodable, Sendable {
    let checkedAt: String
    let latestVersion: String
    let tagName: String
    let releaseUrl: String
    let releaseNotes: String
    let highlights: [String]
    let publishedAt: String?

    private enum CodingKeys: String, CodingKey {
        case checkedAt
        case latestVersion
        case tagName
        case releaseUrl
        case releaseNotes
        case highlights
        case publishedAt
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(checkedAt, forKey: .checkedAt)
        try container.encode(latestVersion, forKey: .latestVersion)
        try container.encode(tagName, forKey: .tagName)
        try container.encode(releaseUrl, forKey: .releaseUrl)
        try container.encode(releaseNotes, forKey: .releaseNotes)
        try container.encode(highlights, forKey: .highlights)
        if let publishedAt = publishedAt {
            try container.encode(publishedAt, forKey: .publishedAt)
        } else {
            try container.encodeNil(forKey: .publishedAt)
        }
    }
}

// MARK: - Cancellation Token & Speed Tracker

final class UpdateCancellationToken: @unchecked Sendable {
    private let lock = NSLock()
    private var cancelled = false
    private weak var activeTask: URLSessionTask?
    private var sleepSemaphore: DispatchSemaphore?

    var isCancelled: Bool {
        lock.lock()
        defer { lock.unlock() }
        return cancelled
    }

    func setActiveTask(_ task: URLSessionTask?) {
        lock.lock()
        let alreadyCancelled = cancelled
        activeTask = task
        lock.unlock()
        if alreadyCancelled {
            task?.cancel()
        }
    }

    func cancel() {
        lock.lock()
        cancelled = true
        let task = activeTask
        let sem = sleepSemaphore
        lock.unlock()
        task?.cancel()
        sem?.signal()
    }

    /// Sleeps up to `seconds`, waking immediately if cancelled. Returns `false` if cancelled.
    func sleepInterruptibly(seconds: TimeInterval) -> Bool {
        guard seconds > 0 else { return !isCancelled }
        let sem = DispatchSemaphore(value: 0)
        lock.lock()
        if cancelled {
            lock.unlock()
            return false
        }
        sleepSemaphore = sem
        lock.unlock()

        _ = sem.wait(timeout: .now() + seconds)

        lock.lock()
        if sleepSemaphore === sem {
            sleepSemaphore = nil
        }
        let result = !cancelled
        lock.unlock()
        return result
    }
}

final class RollingSpeedTracker: @unchecked Sendable {
    private let lock = NSLock()
    private let windowSeconds: TimeInterval
    private var samples: [(time: TimeInterval, bytes: Int64)] = []

    init(windowSeconds: TimeInterval = 3.0) {
        self.windowSeconds = windowSeconds
    }

    func record(bytes: Int64, at now: TimeInterval = Date().timeIntervalSinceReferenceDate) -> Double {
        lock.lock()
        defer { lock.unlock() }
        if bytes > 0 {
            samples.append((now, bytes))
        }
        let cutoff = now - windowSeconds
        while let first = samples.first, first.time < cutoff {
            samples.removeFirst()
        }
        guard !samples.isEmpty else { return 0 }
        let total = samples.reduce(Int64(0)) { $0 + $1.bytes }
        let span = max(now - samples.first!.time, 0.25)
        return Double(total) / span
    }

    func reset() {
        lock.lock()
        samples.removeAll()
        lock.unlock()
    }
}

// MARK: - Redirect Policy & URLSession Delegates

enum AppUpdaterRedirectDecision: Equatable, Sendable {
    case allow(URLRequest)
    case reject(AppUpdateError)
}

private final class SafeUpdaterURLSessionDelegate: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    private let lock = NSLock()
    private let label: String
    private let maxRedirects: Int
    private var redirectCounts: [Int: Int] = [:]
    private var rejectionErrors: [Int: AppUpdateError] = [:]

    init(label: String, maxRedirects: Int = AppUpdater.maxRedirects) {
        self.label = label
        self.maxRedirects = maxRedirects
        super.init()
    }

    func consumeRejectionError(for taskId: Int) -> AppUpdateError? {
        lock.lock()
        defer { lock.unlock() }
        redirectCounts.removeValue(forKey: taskId)
        return rejectionErrors.removeValue(forKey: taskId)
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        let taskId = task.taskIdentifier
        lock.lock()
        let count = redirectCounts[taskId] ?? 0
        lock.unlock()

        let currentUrl = response.url ?? task.currentRequest?.url ?? task.originalRequest?.url
        guard let originUrl = currentUrl else {
            let err = AppUpdateError.insecureUrl("missing origin URL during redirect")
            lock.lock()
            rejectionErrors[taskId] = err
            lock.unlock()
            task.cancel()
            completionHandler(nil)
            return
        }

        let decision = AppUpdater.evaluateRedirect(
            currentUrl: originUrl,
            proposedRequest: request,
            redirectCount: count,
            maxRedirects: maxRedirects,
            label: label
        )

        switch decision {
        case .allow(let sanitizedRequest):
            lock.lock()
            redirectCounts[taskId] = count + 1
            lock.unlock()
            completionHandler(sanitizedRequest)
        case .reject(let err):
            lock.lock()
            rejectionErrors[taskId] = err
            lock.unlock()
            task.cancel()
            completionHandler(nil)
        }
    }
}

private enum StreamAttemptOutcome: Sendable {
    case completed(HTTPURLResponse, Int64)
    case rangeNotSatisfiable
    case retryableFailure(AppUpdateError, Int64)
    case fatalFailure(AppUpdateError)
}

private final class StreamingDownloadDelegate: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    private let lock = NSLock()
    private let label: String
    private let version: String
    private let partFilePath: String
    private let initialOffset: Int64
    private let expectedTotalHint: Int64?
    private let stallTimeoutSeconds: TimeInterval
    private let attempt: Int
    private let maxAttempts: Int
    private let speedTracker: RollingSpeedTracker
    private let cancellationToken: UpdateCancellationToken
    private let onProgress: @Sendable (DownloadProgressSnapshot) -> Void
    private let onComplete: @Sendable (StreamAttemptOutcome) -> Void

    private var redirectCount = 0
    private var rejectionError: AppUpdateError?
    private var rejectedHttpStatus: Int?
    private var rejectedHttpUrl: String?
    private var fileHandle: FileHandle?
    private var bytesDownloaded: Int64
    private var totalBytes: Int64?
    private var httpResponse: HTTPURLResponse?
    private var stalled = false
    private var rangeNotSatisfiable = false
    private var writeError: AppUpdateError?
    private var stallTimer: DispatchSourceTimer?
    private var finished = false
    private var lastEmitTime: TimeInterval = 0
    private var lastEmitPercent: Int = -1
    private weak var activeTask: URLSessionTask?

    init(
        label: String,
        version: String,
        partFilePath: String,
        initialOffset: Int64,
        expectedTotalHint: Int64?,
        stallTimeoutSeconds: TimeInterval,
        attempt: Int,
        maxAttempts: Int,
        speedTracker: RollingSpeedTracker,
        cancellationToken: UpdateCancellationToken,
        onProgress: @escaping @Sendable (DownloadProgressSnapshot) -> Void,
        onComplete: @escaping @Sendable (StreamAttemptOutcome) -> Void
    ) {
        self.label = label
        self.version = version
        self.partFilePath = partFilePath
        self.initialOffset = initialOffset
        self.expectedTotalHint = expectedTotalHint
        self.stallTimeoutSeconds = stallTimeoutSeconds
        self.attempt = attempt
        self.maxAttempts = maxAttempts
        self.speedTracker = speedTracker
        self.cancellationToken = cancellationToken
        self.onProgress = onProgress
        self.onComplete = onComplete
        self.bytesDownloaded = initialOffset
        self.totalBytes = expectedTotalHint
        super.init()
    }

    func attachTask(_ task: URLSessionTask) {
        lock.lock()
        activeTask = task
        armStallTimerLocked()
        lock.unlock()
    }

    private func armStallTimerLocked() {
        stallTimer?.cancel()
        let timer = DispatchSource.makeTimerSource(queue: DispatchQueue.global(qos: .utility))
        timer.schedule(deadline: .now() + stallTimeoutSeconds)
        timer.setEventHandler { [weak self] in
            guard let self = self else { return }
            self.lock.lock()
            if self.finished {
                self.lock.unlock()
                return
            }
            self.stalled = true
            let task = self.activeTask
            self.lock.unlock()
            task?.cancel()
        }
        timer.resume()
        stallTimer = timer
    }

    private func cancelStallTimerLocked() {
        stallTimer?.cancel()
        stallTimer = nil
    }

    static func parseContentRange(_ header: String?) -> (start: Int64, end: Int64, total: Int64?)? {
        guard let raw = header?.trimmingCharacters(in: .whitespacesAndNewlines),
              raw.lowercased().hasPrefix("bytes ") else {
            return nil
        }
        let body = String(raw.dropFirst(6)).trimmingCharacters(in: .whitespaces)
        let slashParts = body.split(separator: "/", maxSplits: 1, omittingEmptySubsequences: false)
        guard slashParts.count == 2 else { return nil }
        let rangePart = String(slashParts[0])
        let totalPart = String(slashParts[1])
        let dashParts = rangePart.split(separator: "-", maxSplits: 1, omittingEmptySubsequences: false)
        guard dashParts.count == 2 else { return nil }
        let startStr = String(dashParts[0])
        let endStr = String(dashParts[1])
        let isAsciiDigits: (String) -> Bool = { str in
            !str.isEmpty && str.unicodeScalars.allSatisfy { $0.value >= 0x30 && $0.value <= 0x39 }
        }
        guard isAsciiDigits(startStr),
              isAsciiDigits(endStr),
              let start = Int64(startStr),
              let end = Int64(endStr),
              start >= 0,
              end >= start else {
            return nil
        }
        let total: Int64?
        if totalPart == "*" {
            total = nil
        } else {
            guard isAsciiDigits(totalPart),
                  let parsedTotal = Int64(totalPart),
                  parsedTotal > end else {
                return nil
            }
            total = parsedTotal
        }
        return (start, end, total)
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        lock.lock()
        let count = redirectCount
        armStallTimerLocked()
        lock.unlock()

        let originUrl = response.url ?? task.currentRequest?.url ?? task.originalRequest?.url
        guard let currentUrl = originUrl else {
            let err = AppUpdateError.insecureUrl("missing origin URL during redirect")
            lock.lock()
            rejectionError = err
            lock.unlock()
            task.cancel()
            completionHandler(nil)
            return
        }

        let decision = AppUpdater.evaluateRedirect(
            currentUrl: currentUrl,
            proposedRequest: request,
            redirectCount: count,
            maxRedirects: AppUpdater.maxRedirects,
            label: label
        )

        switch decision {
        case .allow(let sanitized):
            lock.lock()
            redirectCount = count + 1
            lock.unlock()
            completionHandler(sanitized)
        case .reject(let err):
            lock.lock()
            rejectionError = err
            lock.unlock()
            task.cancel()
            completionHandler(nil)
        }
    }

    func urlSession(
        _ session: URLSession,
        dataTask: URLSessionDataTask,
        didReceive response: URLResponse,
        completionHandler: @escaping (URLSession.ResponseDisposition) -> Void
    ) {
        lock.lock()
        armStallTimerLocked()
        guard let http = response as? HTTPURLResponse else {
            writeError = .networkError("Missing HTTP response for \(label)")
            lock.unlock()
            completionHandler(.cancel)
            return
        }
        httpResponse = http

        if http.statusCode == 416 {
            rangeNotSatisfiable = true
            lock.unlock()
            completionHandler(.cancel)
            return
        }

        guard http.statusCode == 200 || http.statusCode == 206 else {
            rejectedHttpStatus = http.statusCode
            rejectedHttpUrl = http.url?.absoluteString ?? dataTask.originalRequest?.url?.absoluteString ?? ""
            lock.unlock()
            completionHandler(.cancel)
            return
        }

        // Strictly validate HTTP 206 Content-Range BEFORE opening or mutating `.part` on disk.
        // If initialOffset == 0 or Content-Range fails validation, cancel and trigger a clean retry from byte 0.
        var validatedRange: (start: Int64, end: Int64, total: Int64?)? = nil
        if http.statusCode == 206 {
            let crHeader = http.value(forHTTPHeaderField: "Content-Range")
            guard initialOffset > 0,
                  let parsed = Self.parseContentRange(crHeader),
                  parsed.start == initialOffset else {
                rangeNotSatisfiable = true
                lock.unlock()
                completionHandler(.cancel)
                return
            }
            validatedRange = parsed
        }

        let fm = FileManager.default
        if !fm.fileExists(atPath: partFilePath) {
            fm.createFile(atPath: partFilePath, contents: nil, attributes: [.posixPermissions: 0o600])
        }

        do {
            let handle = try FileHandle(forWritingTo: URL(fileURLWithPath: partFilePath))
            if let parsed = validatedRange {
                try handle.seekToEnd()
                bytesDownloaded = initialOffset
                if let t = parsed.total {
                    totalBytes = t
                } else if http.expectedContentLength > 0 {
                    totalBytes = initialOffset + http.expectedContentLength
                } else {
                    totalBytes = parsed.end + 1
                }
            } else {
                // 200 OK (fresh or server ignored Range) -> overwrite from 0
                try handle.truncate(atOffset: 0)
                try handle.seek(toOffset: 0)
                bytesDownloaded = 0
                if http.expectedContentLength > 0 {
                    totalBytes = http.expectedContentLength
                } else {
                    totalBytes = expectedTotalHint
                }
            }
            fileHandle = handle
            lock.unlock()
            completionHandler(.allow)
        } catch {
            writeError = .stagingError("Failed to open staging file: \(error.localizedDescription)")
            lock.unlock()
            completionHandler(.cancel)
        }
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        if cancellationToken.isCancelled {
            dataTask.cancel()
            return
        }

        lock.lock()
        armStallTimerLocked()
        guard let handle = fileHandle else {
            lock.unlock()
            dataTask.cancel()
            return
        }
        do {
            try handle.write(contentsOf: data)
        } catch {
            writeError = .stagingError("Failed writing download chunk: \(error.localizedDescription)")
            lock.unlock()
            dataTask.cancel()
            return
        }

        bytesDownloaded += Int64(data.count)
        let currentBytes = bytesDownloaded
        let currentTotal = totalBytes
        let now = Date().timeIntervalSinceReferenceDate
        let speed = speedTracker.record(bytes: Int64(data.count), at: now)
        let snapshot = DownloadProgressSnapshot(
            version: version,
            bytesDownloaded: currentBytes,
            totalBytes: currentTotal,
            bytesPerSecond: speed,
            attempt: attempt,
            maxAttempts: maxAttempts
        )
        let pct = snapshot.percent ?? -1
        let shouldEmit = (now - lastEmitTime >= 0.1) || (pct != lastEmitPercent && pct == 100) || lastEmitTime == 0
        if shouldEmit {
            lastEmitTime = now
            lastEmitPercent = pct
        }
        lock.unlock()

        if shouldEmit {
            onProgress(snapshot)
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: (any Error)?) {
        lock.lock()
        guard !finished else {
            lock.unlock()
            return
        }
        finished = true
        cancelStallTimerLocked()
        let handle = fileHandle
        fileHandle = nil
        let rejected = rejectionError
        let rejectedStatus = rejectedHttpStatus
        let rejectedUrl = rejectedHttpUrl
        let wasStalled = stalled
        let was416 = rangeNotSatisfiable
        let ioError = writeError
        let http = httpResponse ?? (task.response as? HTTPURLResponse)
        let downloaded = bytesDownloaded
        let expectedTotal = totalBytes
        lock.unlock()

        var syncError: Error? = nil
        if let h = handle {
            do {
                try h.synchronize()
            } catch {
                syncError = error
            }
            try? h.close()
        }

        if let rejected = rejected {
            onComplete(.fatalFailure(rejected))
            return
        }
        if cancellationToken.isCancelled {
            onComplete(.fatalFailure(.cancelled))
            return
        }
        if was416 {
            onComplete(.rangeNotSatisfiable)
            return
        }
        if wasStalled {
            onComplete(.retryableFailure(.networkError("Download stalled for \(Int(stallTimeoutSeconds))s"), downloaded))
            return
        }
        if let ioErr = ioError {
            onComplete(.fatalFailure(ioErr))
            return
        }
        // Check non-200/206 HTTP response rejection BEFORE `if let err = error`, because
        // `completionHandler(.cancel)` in `didReceive response` always delivers `NSURLErrorCancelled`.
        if let statusCode = rejectedStatus {
            let urlStr = rejectedUrl ?? http?.url?.absoluteString ?? task.originalRequest?.url?.absoluteString ?? ""
            let httpErr = AppUpdateError.httpError(
                statusCode: statusCode,
                detail: HTTPURLResponse.localizedString(forStatusCode: statusCode),
                url: urlStr
            )
            if statusCode == 429 || (500...599).contains(statusCode) {
                onComplete(.retryableFailure(httpErr, downloaded))
            } else {
                onComplete(.fatalFailure(httpErr))
            }
            return
        }
        if let err = error {
            onComplete(.retryableFailure(.networkError(err.localizedDescription), downloaded))
            return
        }
        if let syncErr = syncError {
            onComplete(.fatalFailure(.stagingError("fsync failed: \(syncErr.localizedDescription)")))
            return
        }
        guard let http = http else {
            onComplete(.retryableFailure(.networkError("No HTTP response received for \(label)"), downloaded))
            return
        }
        if http.statusCode == 429 || (500...599).contains(http.statusCode) {
            let urlStr = http.url?.absoluteString ?? task.originalRequest?.url?.absoluteString ?? ""
            onComplete(.retryableFailure(
                .httpError(
                    statusCode: http.statusCode,
                    detail: HTTPURLResponse.localizedString(forStatusCode: http.statusCode),
                    url: urlStr
                ),
                downloaded
            ))
            return
        }
        guard http.statusCode == 200 || http.statusCode == 206 else {
            let urlStr = http.url?.absoluteString ?? task.originalRequest?.url?.absoluteString ?? ""
            onComplete(.fatalFailure(
                .httpError(
                    statusCode: http.statusCode,
                    detail: HTTPURLResponse.localizedString(forStatusCode: http.statusCode),
                    url: urlStr
                )
            ))
            return
        }
        if let expected = expectedTotal, expected > 0, downloaded < expected {
            onComplete(.retryableFailure(
                .networkError("Truncated download: received \(downloaded) of \(expected) bytes"),
                downloaded
            ))
            return
        }
        onComplete(.completed(http, downloaded))
    }
}

private final class ResultBox<T>: @unchecked Sendable {
    private let lock = NSLock()
    private var value: T?

    func set(_ newValue: T) {
        lock.lock()
        value = newValue
        lock.unlock()
    }

    func get() -> T? {
        lock.lock()
        defer { lock.unlock() }
        return value
    }
}

// MARK: - GitHub API & Static Manifest Wire Payloads

private struct GitHubReleaseAssetPayload: Decodable {
    let name: String?
    let browser_download_url: String?
    let size: Int64?
    let content_type: String?
}

private struct GitHubReleasePayload: Decodable {
    let tag_name: String?
    let name: String?
    let body: String?
    let published_at: String?
    let html_url: String?
    let prerelease: Bool?
    let assets: [GitHubReleaseAssetPayload]?
}

private struct GitHubErrorPayload: Decodable {
    let message: String?
}

private struct LatestManifestAssetPayload: Decodable {
    let url: String?
    let size: Int64?
    let sha256: String?
}

private struct LatestManifestPayload: Decodable {
    let schemaVersion: Int?
    let version: String?
    let tag: String?
    let name: String?
    let publishedAt: String?
    let releaseUrl: String?
    let notes: String?
    let notesByLocale: [String: String]?
    let checksumsFile: String?
    let assets: [String: LatestManifestAssetPayload]?
}

// MARK: - Native AppUpdater

struct AppUpdaterEnvironment: Sendable {
    let repo: String
    let apiBase: String
    let isCustomApiBase: Bool
    let downloadBase: String?
    let latestManifestUrl: String?
    let mirrorUrl: String?
    let humaGithubToken: String?
    let githubToken: String?
    let stallTimeoutSeconds: TimeInterval
    let retryBackoffSeconds: [TimeInterval]

    init(
        repo: String = AppUpdater.defaultRepo,
        apiBase: String = AppUpdater.defaultApiBase,
        isCustomApiBase: Bool? = nil,
        downloadBase: String? = nil,
        latestManifestUrl: String? = nil,
        mirrorUrl: String? = nil,
        humaGithubToken: String? = nil,
        githubToken: String? = nil,
        stallTimeoutSeconds: TimeInterval = AppUpdater.defaultStallTimeoutSeconds,
        retryBackoffSeconds: [TimeInterval] = AppUpdater.defaultRetryBackoffSeconds
    ) {
        self.repo = repo
        self.apiBase = apiBase
        self.isCustomApiBase = isCustomApiBase ?? (apiBase != AppUpdater.defaultApiBase)
        self.downloadBase = downloadBase
        self.latestManifestUrl = latestManifestUrl
        self.mirrorUrl = mirrorUrl
        self.humaGithubToken = humaGithubToken
        self.githubToken = githubToken
        self.stallTimeoutSeconds = stallTimeoutSeconds
        self.retryBackoffSeconds = retryBackoffSeconds
    }

    static func fromProcessEnvironment(_ env: [String: String] = ProcessInfo.processInfo.environment) -> AppUpdaterEnvironment {
        let repo = env["HUMA_REPO"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        let rawApiBase = env["HUMA_RELEASES_API_URL"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        let hasCustomApi = (rawApiBase?.isEmpty == false)
        let downloadBase = env["HUMA_RELEASES_DOWNLOAD_BASE"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        let preferredManifestUrl = env["HUMA_RELEASES_MANIFEST_URL"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        let legacyManifestUrl = env["HUMA_LATEST_MANIFEST_URL"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        let manifestUrl = (preferredManifestUrl?.isEmpty == false) ? preferredManifestUrl : legacyManifestUrl
        let mirrorUrl = env["HUMA_UPDATE_MIRROR"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        let humaToken = env["HUMA_GITHUB_TOKEN"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        let ghToken = env["GITHUB_TOKEN"]?.trimmingCharacters(in: .whitespacesAndNewlines)

        let stallSec: TimeInterval
        if let rawStall = env["HUMA_UPDATE_STALL_TIMEOUT_SEC"]?.trimmingCharacters(in: .whitespacesAndNewlines),
           let parsed = Double(rawStall), parsed > 0 {
            stallSec = parsed
        } else {
            stallSec = AppUpdater.defaultStallTimeoutSeconds
        }

        let backoffs: [TimeInterval]
        if let rawDelayMs = env["HUMA_UPDATE_RETRY_DELAY_MS"]?.trimmingCharacters(in: .whitespacesAndNewlines),
           let parsedMs = Double(rawDelayMs), parsedMs >= 0 {
            let sec = parsedMs / 1000.0
            backoffs = [sec, sec, sec, sec]
        } else {
            backoffs = AppUpdater.defaultRetryBackoffSeconds
        }

        return AppUpdaterEnvironment(
            repo: (repo?.isEmpty == false) ? repo! : AppUpdater.defaultRepo,
            apiBase: hasCustomApi ? rawApiBase! : AppUpdater.defaultApiBase,
            isCustomApiBase: hasCustomApi,
            downloadBase: (downloadBase?.isEmpty == false) ? downloadBase : nil,
            latestManifestUrl: (manifestUrl?.isEmpty == false) ? manifestUrl : nil,
            mirrorUrl: (mirrorUrl?.isEmpty == false) ? mirrorUrl : nil,
            humaGithubToken: (humaToken?.isEmpty == false) ? humaToken : nil,
            githubToken: (ghToken?.isEmpty == false) ? ghToken : nil,
            stallTimeoutSeconds: stallSec,
            retryBackoffSeconds: backoffs
        )
    }
}

final class AppUpdater: Sendable {
    static let defaultRepo = "langchou/huma"
    static let defaultApiBase = "https://api.github.com"
    static let unifiedChecksumsAssetName = "SHA256SUMS"
    static let legacyChecksumsAssetName = "checksums-macos-app.txt"
    static let stagingDirName = ".huma-update"
    static let stagedPayloadName = "payload"
    static let maxRedirects = 5
    static let backgroundCheckIntervalSeconds: TimeInterval = 6 * 3600
    static let launchCheckDelaySeconds: TimeInterval = 5.0
    static let defaultStallTimeoutSeconds: TimeInterval = 30.0
    static let defaultRetryBackoffSeconds: [TimeInterval] = [2.0, 4.0, 8.0, 16.0]
    static let maxChecksumsFileBytes = 1024 * 1024
    private static let lsregisterPath = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"

    static func isRunningUnderRosetta() -> Bool {
        var translated: Int32 = 0
        var size = MemoryLayout<Int32>.size
        let rc = sysctlbyname("sysctl.proc_translated", &translated, &size, nil, 0)
        return rc == 0 && translated == 1
    }

    static func resolveTargetZipAssetName(isArm64Build: Bool, isTranslatedUnderRosetta: Bool) -> String {
        if isArm64Build || isTranslatedUnderRosetta {
            return "Huma-darwin-arm64.zip"
        }
        return "Huma-darwin-x64.zip"
    }

    static var targetZipAssetName: String {
        #if arch(arm64)
        return resolveTargetZipAssetName(isArm64Build: true, isTranslatedUnderRosetta: false)
        #else
        return resolveTargetZipAssetName(isArm64Build: false, isTranslatedUnderRosetta: isRunningUnderRosetta())
        #endif
    }

    // Strict positional-argument swap helper: ZERO path interpolation inside script code.
    // fd 3 = readiness pipe back to parent ("READY\n")
    // $1 = currentPid, $2 = targetAppPath, $3 = stagedPayloadPath, $4 = stagingRootDir,
    // $5 = relaunchLogPath, [$6 = "--no-relaunch"]
    static let swapHelperScript: String = """
    set -u
    trap '' HUP
    PID="$1"
    TARGET="${2%/}"
    STAGED="${3%/}"
    STAGING_ROOT="${4%/}"
    LOG_FILE="${5:-}"
    NO_RELAUNCH="${6:-}"

    log_line() {
      if [ -n "$LOG_FILE" ]; then
        LOG_DIR="$(dirname "$LOG_FILE")"
        mkdir -p -- "$LOG_DIR" 2>/dev/null || true
        printf '%s [swap-helper pid=%s] %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo now)" "$$" "$1" >> "$LOG_FILE" 2>/dev/null || true
      fi
    }

    # Signal parent that detached helper is alive in its own session before parent exits
    printf 'READY\n' >&3 2>/dev/null || true
    exec 3>&- 2>/dev/null || true

    log_line "started target=$TARGET staged=$STAGED pid=$PID no_relaunch=$NO_RELAUNCH"

    if [ -n "$PID" ] && [ "$PID" != "0" ]; then
      i=0
      while [ "$i" -lt 150 ]; do
        if ! kill -0 "$PID" 2>/dev/null; then
          break
        fi
        sleep 0.1
        i=$((i + 1))
      done
      if kill -0 "$PID" 2>/dev/null; then
        log_line "abort: parent pid=$PID still alive after 15s timeout"
        exit 1
      fi
    fi

    if [ ! -d "$TARGET" ] || [ -L "$TARGET" ]; then
      log_line "abort: target is not a real directory"
      exit 1
    fi
    if [ ! -d "$STAGED" ] || [ -L "$STAGED" ]; then
      log_line "abort: staged payload is not a real directory"
      exit 1
    fi

    PARENT_DIR="$(dirname "$TARGET")"
    RETIRE_ROOT="${PARENT_DIR}/.huma-update"
    mkdir -p -- "$RETIRE_ROOT" 2>/dev/null || true
    chmod 700 -- "$RETIRE_ROOT" 2>/dev/null || true
    RETIRED="${RETIRE_ROOT}/retired-$$"
    BACKUP="$RETIRED"

    rm -rf -- "$BACKUP" 2>/dev/null || true
    if [ -e "$BACKUP" ] || [ -L "$BACKUP" ]; then
      log_line "abort: retire destination still exists ($BACKUP)"
      if [ "$NO_RELAUNCH" != "--no-relaunch" ]; then
        /usr/bin/open -n "$TARGET" >/dev/null 2>&1 || true
      fi
      exit 1
    fi

    SWAP_OK=0
    if mv -- "$TARGET" "$BACKUP"; then
      if mv -- "$STAGED" "$TARGET"; then
        SWAP_OK=1
        log_line "swap succeeded; old bundle retired to $BACKUP"
      else
        log_line "swap move staged->target failed; rolling back from $BACKUP"
        rm -rf -- "$TARGET" 2>/dev/null || true
        mv -- "$BACKUP" "$TARGET" 2>/dev/null || true
      fi
    else
      log_line "swap move target->retired failed"
    fi

    # Retire-not-delete: keep $BACKUP (non-.app suffix) on disk until next app boot cleans it up.
    # Clean separate staging root only if it differs from $RETIRE_ROOT.
    if [ -n "$STAGING_ROOT" ] && [ "$STAGING_ROOT" != "$RETIRE_ROOT" ]; then
      rm -rf -- "$STAGING_ROOT" 2>/dev/null || true
    fi

    if [ "$NO_RELAUNCH" != "--no-relaunch" ]; then
      LAUNCHED=0
      for delay in 0.5 1 1 2 2 3 4; do
        if /usr/bin/open -n "$TARGET" >/dev/null 2>&1; then
          LAUNCHED=1
          log_line "relaunched via open -n after wait"
          break
        fi
        log_line "open -n failed; retrying in ${delay}s"
        sleep "$delay"
      done
      if [ "$LAUNCHED" -ne 1 ]; then
        EXEC_BIN="${TARGET}/Contents/MacOS/Huma"
        if [ -x "$EXEC_BIN" ]; then
          log_line "open -n exhausted retries; falling back to direct exec $EXEC_BIN"
          exec "$EXEC_BIN"
        fi
      fi
    fi

    if [ "$SWAP_OK" -eq 1 ]; then
      exit 0
    fi
    exit 1
    """

    let config: AppConfig
    let updaterEnv: AppUpdaterEnvironment

    init(
        config: AppConfig,
        updaterEnv: AppUpdaterEnvironment = .fromProcessEnvironment()
    ) {
        self.config = config
        self.updaterEnv = updaterEnv
    }

    // MARK: - Validation & Date Helpers

    private static let loopbackHosts: Set<String> = ["127.0.0.1", "localhost", "::1", "[::1]"]
    private static let canonicalGitHubAssetHosts: Set<String> = [
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
        "api.github.com",
    ]
    private static let urlPathSegmentAllowed: CharacterSet =
        CharacterSet.urlPathAllowed.subtracting(CharacterSet(charactersIn: "/"))

    static func parseIso8601Date(_ raw: String?) -> Date? {
        guard let iso = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !iso.isEmpty else {
            return nil
        }
        let formatterWithFrac = ISO8601DateFormatter()
        formatterWithFrac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let formatterBasic = ISO8601DateFormatter()
        formatterBasic.formatOptions = [.withInternetDateTime]
        return formatterWithFrac.date(from: iso) ?? formatterBasic.date(from: iso)
    }

    static func validateRepoSlug(_ raw: String) throws -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let parts = trimmed.split(separator: "/", omittingEmptySubsequences: false)
        guard parts.count == 2 else {
            throw AppUpdateError.invalidRepository(raw)
        }
        let owner = String(parts[0])
        let repo = String(parts[1])
        let isValidPart: (String) -> Bool = { part in
            guard !part.isEmpty, part != ".", part != ".." else { return false }
            return part.unicodeScalars.allSatisfy { s in
                (s.value >= 0x30 && s.value <= 0x39)
                    || (s.value >= 0x41 && s.value <= 0x5A)
                    || (s.value >= 0x61 && s.value <= 0x7A)
                    || s == "." || s == "_" || s == "-"
            }
        }
        guard isValidPart(owner), isValidPart(repo) else {
            throw AppUpdateError.invalidRepository(raw)
        }
        return trimmed
    }

    static func isLoopbackHost(_ host: String) -> Bool {
        return loopbackHosts.contains(host.lowercased())
    }

    static func isGitHubApiUrl(_ url: URL) -> Bool {
        return url.scheme?.lowercased() == "https" && url.host?.lowercased() == "api.github.com"
    }

    static func validateUpdaterUrl(_ raw: String, label: String) throws -> URL {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            throw AppUpdateError.insecureUrl("empty \(label) URL")
        }
        if trimmed.unicodeScalars.contains(where: { $0.value < 0x20 || $0.value == 0x7F }) {
            throw AppUpdateError.insecureUrl("control characters in \(label) URL")
        }
        guard let url = URL(string: trimmed),
              let scheme = url.scheme?.lowercased(),
              let host = url.host?.lowercased(),
              !host.isEmpty else {
            throw AppUpdateError.insecureUrl("invalid \(label) URL: \(raw)")
        }
        if scheme == "https" {
            return url
        }
        if scheme == "http" && isLoopbackHost(host) {
            return url
        }
        throw AppUpdateError.insecureUrl("\(raw) (only https: or loopback http: is allowed for \(label))")
    }

    static func validateManifestAssetUrl(_ raw: String, assetName: String) throws -> URL {
        let url = try validateUpdaterUrl(raw, label: "release manifest asset '\(assetName)'")
        guard url.user == nil, url.password == nil else {
            throw AppUpdateError.insecureUrl("embedded credentials in manifest asset URL for '\(assetName)'")
        }
        guard let host = url.host?.lowercased(), !host.isEmpty else {
            throw AppUpdateError.insecureUrl("missing host in manifest asset URL for '\(assetName)'")
        }
        guard canonicalGitHubAssetHosts.contains(host) || isLoopbackHost(host) else {
            throw AppUpdateError.insecureUrl(
                "untrusted manifest asset host '\(host)' for '\(assetName)'"
            )
        }
        return url
    }

    static func parseContentRange(_ header: String?) -> (start: Int64, end: Int64, total: Int64?)? {
        return StreamingDownloadDelegate.parseContentRange(header)
    }

    static func validateMirrorUrl(_ raw: String?) -> String? {
        guard let raw = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else {
            return nil
        }
        if raw.contains("?") || raw.contains("#") {
            return nil
        }
        if raw.unicodeScalars.contains(where: {
            $0.value <= 0x20 || $0.value == 0x7F || CharacterSet.whitespacesAndNewlines.contains($0)
        }) {
            return nil
        }
        guard let url = try? validateUpdaterUrl(raw, label: "download mirror"),
              url.user == nil,
              url.password == nil,
              url.query == nil,
              url.fragment == nil else {
            return nil
        }
        return raw.replacingOccurrences(of: #"/+$"#, with: "", options: .regularExpression)
    }

    static func applyMirrorPrefix(to targetUrlString: String, mirror: String?) -> URL? {
        guard let cleanMirror = validateMirrorUrl(mirror),
              !targetUrlString.unicodeScalars.contains(where: {
                  $0.value <= 0x20 || $0.value == 0x7F || CharacterSet.whitespacesAndNewlines.contains($0)
              }),
              let targetUrl = try? validateUpdaterUrl(targetUrlString, label: "mirror target"),
              targetUrl.user == nil,
              targetUrl.password == nil,
              let scheme = targetUrl.scheme?.lowercased(),
              let host = targetUrl.host?.lowercased() else {
            return nil
        }
        let mirrorIsLoopback = (URL(string: cleanMirror)?.host).map { isLoopbackHost($0) } ?? false
        let isGitHubDownloadHost =
            host == "github.com"
            || host == "objects.githubusercontent.com"
            || host == "release-assets.githubusercontent.com"
        if isGitHubDownloadHost {
            guard scheme == "https" else { return nil }
        } else if mirrorIsLoopback && isLoopbackHost(host) {
            guard scheme == "https" || scheme == "http" else { return nil }
        } else {
            return nil
        }
        let candidate = "\(cleanMirror)/\(targetUrlString)"
        return try? validateUpdaterUrl(candidate, label: "mirrored download")
    }

    static func urlOrigin(_ url: URL) -> (scheme: String, host: String, port: Int)? {
        guard let scheme = url.scheme?.lowercased(),
              let host = url.host?.lowercased(),
              !host.isEmpty else {
            return nil
        }
        let defaultPort: Int
        switch scheme {
        case "https": defaultPort = 443
        case "http": defaultPort = 80
        default: defaultPort = -1
        }
        return (scheme, host, url.port ?? defaultPort)
    }

    static func evaluateRedirect(
        currentUrl: URL,
        proposedRequest: URLRequest,
        redirectCount: Int,
        maxRedirects: Int = AppUpdater.maxRedirects,
        label: String = "update request"
    ) -> AppUpdaterRedirectDecision {
        if redirectCount >= maxRedirects {
            return .reject(.tooManyRedirects(label))
        }
        guard let nextUrl = proposedRequest.url else {
            return .reject(.insecureUrl("missing redirect target for \(label)"))
        }
        do {
            _ = try validateUpdaterUrl(nextUrl.absoluteString, label: "redirected \(label)")
        } catch let err as AppUpdateError {
            return .reject(err)
        } catch {
            return .reject(.insecureUrl(error.localizedDescription))
        }

        if currentUrl.scheme?.lowercased() == "https" && nextUrl.scheme?.lowercased() != "https" {
            return .reject(.protocolDowngrade(from: currentUrl.absoluteString, to: nextUrl.absoluteString))
        }

        let currentOrigin = urlOrigin(currentUrl)
        let nextOrigin = urlOrigin(nextUrl)
        let isSameOrigin: Bool
        if let lhs = currentOrigin, let rhs = nextOrigin {
            isSameOrigin = (lhs.scheme == rhs.scheme && lhs.host == rhs.host && lhs.port == rhs.port)
        } else {
            isSameOrigin = false
        }

        if isSameOrigin {
            return .allow(proposedRequest)
        }

        // Cross-origin redirect: rebuild request without Authorization / Proxy-Authorization headers
        var sanitized = URLRequest(
            url: nextUrl,
            cachePolicy: proposedRequest.cachePolicy,
            timeoutInterval: proposedRequest.timeoutInterval
        )
        sanitized.httpMethod = proposedRequest.httpMethod ?? "GET"
        if let headers = proposedRequest.allHTTPHeaderFields {
            for (key, value) in headers {
                let lower = key.lowercased()
                if lower == "authorization" || lower == "proxy-authorization" {
                    continue
                }
                sanitized.setValue(value, forHTTPHeaderField: key)
            }
        }
        sanitized.setValue(nil, forHTTPHeaderField: "Authorization")
        sanitized.setValue(nil, forHTTPHeaderField: "Proxy-Authorization")
        return .allow(sanitized)
    }

    func releasesPageUrl(fallbackUrl: String? = nil) -> URL {
        if let safe = safeHttpsReleaseUrl(fallbackUrl) {
            return safe
        }
        if let repo = try? Self.validateRepoSlug(updaterEnv.repo),
           let url = URL(string: "https://github.com/\(repo)/releases/latest") {
            return url
        }
        return URL(string: "https://github.com/\(Self.defaultRepo)/releases/latest")!
    }

    func effectiveMirrorUrl(preferences: UpdatePreferences? = nil) -> String? {
        if let envMirror = Self.validateMirrorUrl(updaterEnv.mirrorUrl) {
            return envMirror
        }
        let prefs = preferences ?? UpdatePreferencesStore.load(configPath: config.configPath)
        return Self.validateMirrorUrl(prefs.mirror)
    }

    // MARK: - Release Notes Localization & Highlights

    private static func normalizeMarkerLocale(_ raw: String) -> AppLocale? {
        let lower = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if lower == "zh" || lower == "zh-cn" || lower == "zh_cn" || lower.hasPrefix("zh-hans") {
            return .zhCN
        }
        if lower == "en" || lower == "en-us" || lower == "en_us" || lower.hasPrefix("en-") {
            return .en
        }
        return nil
    }

    private static func trimMarkdownDividers(_ text: String) -> String {
        let lines = text.components(separatedBy: "\n")
        var start = 0
        var end = lines.count

        let isBlankOrRule: (String) -> Bool = { line in
            let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty { return true }
            if trimmed.count >= 3 {
                let chars = Set(trimmed)
                if chars.count == 1, let only = chars.first, (only == "-" || only == "*" || only == "_") {
                    return true
                }
            }
            return false
        }

        while start < end && isBlankOrRule(lines[start]) {
            start += 1
        }
        while end > start && isBlankOrRule(lines[end - 1]) {
            end -= 1
        }
        guard start < end else { return "" }
        return lines[start..<end].joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func classifyBilingualHeading(_ rawHeading: String) -> AppLocale? {
        var cleaned = rawHeading
            .replacingOccurrences(of: "`", with: "")
            .replacingOccurrences(of: "*", with: "")
            .replacingOccurrences(of: "_", with: "")
            .replacingOccurrences(of: "~", with: "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        while cleaned.hasSuffix(":") || cleaned.hasSuffix("：") {
            cleaned.removeLast()
        }
        cleaned = cleaned.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleaned.isEmpty else { return nil }

        let zhPattern = #"^(?:(?:中文更新说明|更新说明|更新日志|更新内容|新版特性|版本说明|简体中文|中文(?:版|说明|更新日志)?)(?:\s*\(zh(?:-cn)?\))?|(?:what['’]?s\s+new|release\s+notes|changelog)\s*\(zh(?:-cn)?\))$"#
        let enPattern = #"^(?:what['’]?s\s+(?:new|changed)(?:\s+in\s+v?[\w.-]+)?(?:\s*\(en(?:glish)?\))?|english(?:\s+(?:release\s+notes|changelog|notes))?(?:\s*\(en\))?|release\s+notes(?:\s*\(en(?:glish)?\))?|changelog(?:\s*\(en(?:glish)?\))?)$"#

        if let zhRegex = try? NSRegularExpression(pattern: zhPattern, options: [.caseInsensitive]),
           zhRegex.firstMatch(in: cleaned, range: NSRange(cleaned.startIndex..., in: cleaned)) != nil {
            return .zhCN
        }
        if let enRegex = try? NSRegularExpression(pattern: enPattern, options: [.caseInsensitive]),
           enRegex.firstMatch(in: cleaned, range: NSRange(cleaned.startIndex..., in: cleaned)) != nil {
            return .en
        }
        return nil
    }

    static func extractLocalizedReleaseNotes(_ body: String, locale: AppLocale) -> String {
        let normalized = body
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard !normalized.isEmpty else { return "" }

        // Strategy 1: Explicit paired HTML comment blocks (`<!-- lang:en --> ... <!-- /lang:en -->`)
        let commentPattern = #"<!--\s*lang\s*:\s*([a-zA-Z0-9_-]+)\s*-->([\s\S]*?)<!--\s*/\s*lang(?:\s*:\s*\1)?\s*-->"#
        if let regex = try? NSRegularExpression(pattern: commentPattern, options: [.caseInsensitive]) {
            let fullRange = NSRange(normalized.startIndex..., in: normalized)
            let matches = regex.matches(in: normalized, range: fullRange)
            var enBlocks: [String] = []
            var zhBlocks: [String] = []
            var matchedAny = false

            for match in matches {
                guard match.numberOfRanges >= 3,
                      let tagRange = Range(match.range(at: 1), in: normalized),
                      let bodyRange = Range(match.range(at: 2), in: normalized) else {
                    continue
                }
                let tag = String(normalized[tagRange])
                guard let tagLocale = normalizeMarkerLocale(tag) else { continue }
                matchedAny = true
                let inner = trimMarkdownDividers(String(normalized[bodyRange]))
                if !inner.isEmpty {
                    switch tagLocale {
                    case .en: enBlocks.append(inner)
                    case .zhCN: zhBlocks.append(inner)
                    }
                }
            }

            if matchedAny {
                let primary = (locale == .zhCN) ? zhBlocks : enBlocks
                if !primary.isEmpty {
                    return primary.joined(separator: "\n\n")
                }
                let fallback = (locale == .zhCN) ? enBlocks : zhBlocks
                if !fallback.isEmpty {
                    return fallback.joined(separator: "\n\n")
                }
            }
        }

        // Strategy 1b: Open-only HTML comment markers (`<!-- lang:en --> ... <!-- lang:zh-CN --> ...`)
        let openMarkerPattern = #"<!--\s*lang\s*:\s*([a-zA-Z0-9_-]+)\s*-->"#
        if let openRegex = try? NSRegularExpression(pattern: openMarkerPattern, options: [.caseInsensitive]) {
            let fullRange = NSRange(normalized.startIndex..., in: normalized)
            let openMatches = openRegex.matches(in: normalized, range: fullRange)
            var sections: [(locale: AppLocale, range: Range<String.Index>)] = []
            for match in openMatches {
                guard match.numberOfRanges >= 2,
                      let fullMatchRange = Range(match.range(at: 0), in: normalized),
                      let tagRange = Range(match.range(at: 1), in: normalized),
                      let tagLocale = normalizeMarkerLocale(String(normalized[tagRange])) else {
                    continue
                }
                sections.append((tagLocale, fullMatchRange))
            }
            if !sections.isEmpty {
                var enBlocks: [String] = []
                var zhBlocks: [String] = []
                for i in 0..<sections.count {
                    let start = sections[i].range.upperBound
                    let end = (i + 1 < sections.count) ? sections[i + 1].range.lowerBound : normalized.endIndex
                    let cleaned = trimMarkdownDividers(String(normalized[start..<end]))
                    if !cleaned.isEmpty {
                        switch sections[i].locale {
                        case .en: enBlocks.append(cleaned)
                        case .zhCN: zhBlocks.append(cleaned)
                        }
                    }
                }
                let primary = (locale == .zhCN) ? zhBlocks : enBlocks
                if !primary.isEmpty {
                    return primary.joined(separator: "\n\n")
                }
                let fallback = (locale == .zhCN) ? enBlocks : zhBlocks
                if !fallback.isEmpty {
                    return fallback.joined(separator: "\n\n")
                }
            }
        }

        // Strategy 2: Bilingual headings (only split when BOTH English and Chinese headings exist)
        let lines = normalized.components(separatedBy: "\n")
        var markers: [(lineIndex: Int, locale: AppLocale)] = []
        var inCodeFence = false
        let headingRegex = try? NSRegularExpression(pattern: #"^(#{1,3})\s+(.+?)\s*$"#)

        for (idx, line) in lines.enumerated() {
            if line.trimmingCharacters(in: .whitespaces).hasPrefix("```") {
                inCodeFence.toggle()
                continue
            }
            if inCodeFence { continue }
            guard let regex = headingRegex,
                  let match = regex.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)),
                  match.numberOfRanges >= 3,
                  let textRange = Range(match.range(at: 2), in: line) else {
                continue
            }
            let headingText = String(line[textRange])
            if let headingLocale = classifyBilingualHeading(headingText) {
                markers.append((idx, headingLocale))
            }
        }

        let hasEn = markers.contains { $0.locale == .en }
        let hasZh = markers.contains { $0.locale == .zhCN }
        if hasEn && hasZh {
            var sections: [String] = []
            for i in 0..<markers.count {
                let current = markers[i]
                guard current.locale == locale else { continue }
                let endLine = (i + 1 < markers.count) ? markers[i + 1].lineIndex : lines.count
                if current.lineIndex + 1 < endLine {
                    let slice = lines[(current.lineIndex + 1)..<endLine].joined(separator: "\n")
                    let cleaned = trimMarkdownDividers(slice)
                    if !cleaned.isEmpty {
                        sections.append(cleaned)
                    }
                }
            }
            if !sections.isEmpty {
                return sections.joined(separator: "\n\n")
            }
        }

        // Strategy 3: Fallback cleanly to full body
        return normalized
    }

    private static func stripInlineMarkdown(_ text: String) -> String {
        var s = text
        let patterns: [(String, String)] = [
            (#"\[([^\]]+)\]\(([^)]+)\)"#, "$1"),
            (#"`([^`]+)`"#, "$1"),
            (#"\*\*([^*]+)\*\*"#, "$1"),
            (#"__([^_]+)__"#, "$1"),
        ]
        for (pattern, template) in patterns {
            if let regex = try? NSRegularExpression(pattern: pattern) {
                s = regex.stringByReplacingMatches(
                    in: s,
                    range: NSRange(s.startIndex..., in: s),
                    withTemplate: template
                )
            }
        }
        let collapsed = s.components(separatedBy: .whitespacesAndNewlines)
            .filter { !$0.isEmpty }
            .joined(separator: " ")
        return collapsed.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    static func extractReleaseHighlights(_ body: String, maxBullets: Int = 3, locale: AppLocale) -> [String] {
        guard maxBullets > 0 else { return [] }
        let localized = extractLocalizedReleaseNotes(body, locale: locale)
        guard !localized.isEmpty else { return [] }

        var bullets: [String] = []
        var fallbackParagraphs: [String] = []
        var inCodeFence = false

        for rawLine in localized.components(separatedBy: "\n") {
            let trimmed = rawLine.trimmingCharacters(in: .whitespaces)
            if trimmed.hasPrefix("```") {
                inCodeFence.toggle()
                continue
            }
            if inCodeFence || trimmed.isEmpty || trimmed.hasPrefix("#") || trimmed.hasPrefix("<!--") {
                continue
            }
            if trimmed.hasPrefix("- ") || trimmed.hasPrefix("* ") || trimmed.hasPrefix("• ") {
                let item = stripInlineMarkdown(String(trimmed.dropFirst(2)))
                if !item.isEmpty {
                    bullets.append(item)
                    if bullets.count >= maxBullets { break }
                }
            } else if fallbackParagraphs.count < maxBullets {
                let cleaned = stripInlineMarkdown(trimmed)
                if !cleaned.isEmpty && !cleaned.allSatisfy({ $0 == "-" || $0 == "*" || $0 == "_" }) {
                    fallbackParagraphs.append(cleaned)
                }
            }
        }
        return bullets.isEmpty ? fallbackParagraphs : bullets
    }

    // MARK: - Checksum Parsing & Streaming SHA-256

    static func parseChecksumsFile(_ content: String) -> [String: String] {
        var result: [String: String] = [:]
        guard let regex = try? NSRegularExpression(pattern: #"^([0-9a-fA-F]{64})\s+\*?(.+)$"#) else {
            return result
        }
        for rawLine in content.components(separatedBy: .newlines) {
            let line = rawLine.trimmingCharacters(in: .whitespacesAndNewlines)
            if line.isEmpty || line.hasPrefix("#") { continue }
            guard let match = regex.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)),
                  match.numberOfRanges >= 3,
                  let digestRange = Range(match.range(at: 1), in: line),
                  let nameRange = Range(match.range(at: 2), in: line) else {
                continue
            }
            let digest = String(line[digestRange]).lowercased()
            var name = String(line[nameRange]).trimmingCharacters(in: .whitespacesAndNewlines)
            if name.hasPrefix("./") {
                name = String(name.dropFirst(2))
            }
            guard !name.isEmpty else { continue }
            result[name] = digest
            let base = (name as NSString).lastPathComponent
            if !base.isEmpty && result[base] == nil {
                result[base] = digest
            }
        }
        return result
    }

    static func computeStreamingSha256(fileURL: URL) throws -> String {
        let handle = try FileHandle(forReadingFrom: fileURL)
        defer { try? handle.close() }

        var hasher = SHA256()
        let chunkSize = 256 * 1024
        while true {
            let chunk: Data? = try autoreleasepool {
                try handle.read(upToCount: chunkSize)
            }
            guard let data = chunk, !data.isEmpty else { break }
            hasher.update(data: data)
        }
        let digest = hasher.finalize()
        return digest.map { String(format: "%02x", $0) }.joined()
    }

    // MARK: - Update Cache Atomic Read/Write & Freshness

    static func isUpdateCacheStale(
        _ cache: UpdateCheckModel?,
        now: Date = Date(),
        interval: TimeInterval = backgroundCheckIntervalSeconds
    ) -> Bool {
        guard let date = parseIso8601Date(cache?.checkedAt) else {
            return true
        }
        return now.timeIntervalSince(date) >= interval
    }

    static func writeUpdateCacheAtomically(
        release: AppUpdateReleaseInfo,
        to cachePath: String,
        locale: AppLocale,
        now: Date = Date()
    ) throws {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]

        let payload = AppUpdateCheckCachePayload(
            checkedAt: formatter.string(from: now),
            latestVersion: release.version,
            tagName: release.tagName,
            releaseUrl: release.htmlUrl,
            releaseNotes: release.body,
            highlights: extractReleaseHighlights(release.body, maxBullets: 3, locale: locale),
            publishedAt: release.publishedAt
        )

        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        var data = try encoder.encode(payload)
        data.append(0x0A)

        let parentDir = (cachePath as NSString).deletingLastPathComponent
        try FileManager.default.createDirectory(atPath: parentDir, withIntermediateDirectories: true)

        let tmpName = ".update-check.tmp.\(ProcessInfo.processInfo.processIdentifier).\(UUID().uuidString)"
        let tmpPath = (parentDir as NSString).appendingPathComponent(tmpName)

        let fd = open(tmpPath, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, 0o600)
        guard fd >= 0 else {
            throw AppUpdateError.stagingError("open(\(tmpPath)) failed with errno \(errno)")
        }

        var succeeded = false
        defer {
            close(fd)
            if !succeeded {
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
                    throw AppUpdateError.stagingError("write(\(tmpPath)) failed with errno \(errno)")
                }
                totalWritten += written
            }
        }

        if fchmod(fd, 0o600) != 0 {
            throw AppUpdateError.stagingError("fchmod(\(tmpPath)) failed with errno \(errno)")
        }

        if rename(tmpPath, cachePath) != 0 {
            throw AppUpdateError.stagingError("rename(\(tmpPath), \(cachePath)) failed with errno \(errno)")
        }
        succeeded = true
    }

    // MARK: - Bundle Location, Staged App Validation & Retired Cleanup

    static func validateTargetBundleUpdatable(_ bundleURL: URL) -> Result<String, AppUpdateError> {
        let rawPath = bundleURL.path
        guard bundleURL.pathExtension.lowercased() == "app" else {
            return .failure(.notUpdatableInPlace(.notAppBundle(rawPath)))
        }

        let standardizedPath = bundleURL.standardizedFileURL.path
        if standardizedPath.contains("/AppTranslocation/") {
            return .failure(.notUpdatableInPlace(.appTranslocated(standardizedPath)))
        }
        if standardizedPath == "/Volumes" || standardizedPath.hasPrefix("/Volumes/") {
            return .failure(.notUpdatableInPlace(.mountedVolume(standardizedPath)))
        }

        var st = stat()
        guard lstat(rawPath, &st) == 0 else {
            return .failure(.notUpdatableInPlace(.notAppBundle(rawPath)))
        }
        let fileType = st.st_mode & S_IFMT
        if fileType == S_IFLNK {
            return .failure(.notUpdatableInPlace(.symlinkTarget(rawPath)))
        }
        guard fileType == S_IFDIR else {
            return .failure(.notUpdatableInPlace(.notAppBundle(rawPath)))
        }

        let resolvedPath = bundleURL.resolvingSymlinksInPath().path
        if resolvedPath.contains("/AppTranslocation/") {
            return .failure(.notUpdatableInPlace(.appTranslocated(standardizedPath)))
        }
        if resolvedPath == "/Volumes" || resolvedPath.hasPrefix("/Volumes/") {
            return .failure(.notUpdatableInPlace(.mountedVolume(standardizedPath)))
        }

        let parentDir = (standardizedPath as NSString).deletingLastPathComponent
        let fm = FileManager.default
        guard fm.isWritableFile(atPath: parentDir), access(parentDir, W_OK) == 0 else {
            return .failure(.notUpdatableInPlace(.notWritable(parentDir)))
        }
        guard fm.isWritableFile(atPath: standardizedPath), access(standardizedPath, W_OK) == 0 else {
            return .failure(.notUpdatableInPlace(.notWritable(standardizedPath)))
        }

        return .success(standardizedPath)
    }

    static func validateStagedAppBundle(
        at stagedAppPath: String,
        expectedVersion: String,
        expectedBundleIdentifier: String = AppConfig.bundleIdentifier,
        verifyCodesign: Bool = true
    ) throws {
        func assertRealDirectory(_ path: String, label: String) throws {
            var st = stat()
            guard lstat(path, &st) == 0 else {
                throw AppUpdateError.invalidStagedBundle("\(label) is missing at \(path)")
            }
            let mode = st.st_mode & S_IFMT
            guard mode == S_IFDIR else {
                throw AppUpdateError.invalidStagedBundle("\(label) must be a real directory (not a symlink)")
            }
        }

        func assertRealRegularFile(_ path: String, label: String) throws {
            var st = stat()
            guard lstat(path, &st) == 0 else {
                throw AppUpdateError.invalidStagedBundle("\(label) is missing at \(path)")
            }
            let mode = st.st_mode & S_IFMT
            guard mode == S_IFREG else {
                throw AppUpdateError.invalidStagedBundle("\(label) must be a regular file (not a symlink)")
            }
        }

        try assertRealDirectory(stagedAppPath, label: "Huma.app")
        let contentsDir = (stagedAppPath as NSString).appendingPathComponent("Contents")
        try assertRealDirectory(contentsDir, label: "Contents")

        let infoPlistPath = (contentsDir as NSString).appendingPathComponent("Info.plist")
        try assertRealRegularFile(infoPlistPath, label: "Contents/Info.plist")

        let macOsDir = (contentsDir as NSString).appendingPathComponent("MacOS")
        try assertRealDirectory(macOsDir, label: "Contents/MacOS")

        let executablePath = (macOsDir as NSString).appendingPathComponent("Huma")
        try assertRealRegularFile(executablePath, label: "Contents/MacOS/Huma")
        guard FileManager.default.isExecutableFile(atPath: executablePath) else {
            throw AppUpdateError.invalidStagedBundle("Contents/MacOS/Huma is not executable")
        }

        let resourcesDir = (contentsDir as NSString).appendingPathComponent("Resources")
        try assertRealDirectory(resourcesDir, label: "Contents/Resources")

        let resourcesBinDir = (resourcesDir as NSString).appendingPathComponent("bin")
        try assertRealDirectory(resourcesBinDir, label: "Contents/Resources/bin")

        let bundledCliPath = (resourcesBinDir as NSString).appendingPathComponent("huma")
        try assertRealRegularFile(bundledCliPath, label: "Contents/Resources/bin/huma")
        guard FileManager.default.isExecutableFile(atPath: bundledCliPath) else {
            throw AppUpdateError.invalidStagedBundle("Contents/Resources/bin/huma is not executable")
        }

        let plistData: Data
        do {
            plistData = try Data(contentsOf: URL(fileURLWithPath: infoPlistPath))
        } catch {
            throw AppUpdateError.invalidStagedBundle("Unable to read Info.plist: \(error.localizedDescription)")
        }

        guard let rawPlist = try? PropertyListSerialization.propertyList(from: plistData, options: [], format: nil),
              let plistDict = rawPlist as? [String: Any] else {
            throw AppUpdateError.invalidStagedBundle("Info.plist is not a valid property list dictionary")
        }

        guard let bundleId = plistDict["CFBundleIdentifier"] as? String,
              bundleId == expectedBundleIdentifier else {
            let actual = (plistDict["CFBundleIdentifier"] as? String) ?? "<missing>"
            throw AppUpdateError.invalidStagedBundle("Unexpected CFBundleIdentifier '\(actual)' (expected '\(expectedBundleIdentifier)')")
        }

        guard let bundleExecutable = plistDict["CFBundleExecutable"] as? String,
              bundleExecutable == "Huma" else {
            let actual = (plistDict["CFBundleExecutable"] as? String) ?? "<missing>"
            throw AppUpdateError.invalidStagedBundle("Unexpected CFBundleExecutable '\(actual)' (expected 'Huma')")
        }

        guard let rawShortVersion = plistDict["CFBundleShortVersionString"] as? String,
              isValidSemver(rawShortVersion) else {
            throw AppUpdateError.invalidStagedBundle("Info.plist is missing a valid SemVer CFBundleShortVersionString")
        }
        let actualVersion = normalizeSemver(rawShortVersion)
        let targetVersion = normalizeSemver(expectedVersion)
        guard actualVersion == targetVersion else {
            throw AppUpdateError.invalidStagedBundle("Version mismatch in Info.plist: got '\(actualVersion)', expected '\(targetVersion)'")
        }

        if verifyCodesign {
            let verifyRes = runProcessSync(
                executablePath: "/usr/bin/codesign",
                arguments: ["--verify", "--deep", "--strict", stagedAppPath],
                environment: ProcessInfo.processInfo.environment
            )
            if verifyRes.0 != 0 {
                let detail = verifyRes.2.trimmingCharacters(in: .whitespacesAndNewlines)
                throw AppUpdateError.signatureVerificationFailed(
                    detail.isEmpty ? "codesign exited with status \(verifyRes.0)" : detail
                )
            }
        }
    }

    static func unregisterFromLaunchServicesBestEffort(_ path: String) {
        guard FileManager.default.isExecutableFile(atPath: lsregisterPath) else {
            return
        }
        _ = runProcessSync(
            executablePath: lsregisterPath,
            arguments: ["-u", path],
            environment: ProcessInfo.processInfo.environment
        )
    }

    /// Cleans up retired bundles (`retired-*`) and stale temp staging work dirs (`stage-*`)
    /// from `<parentDir>/.huma-update/` on next app boot (never follows symlinks).
    @discardableResult
    static func cleanupRetiredBundles(forBundleURL bundleURL: URL) -> Int {
        let parentDir = (bundleURL.standardizedFileURL.path as NSString).deletingLastPathComponent
        let updateRoot = (parentDir as NSString).appendingPathComponent(stagingDirName)

        var rootStat = stat()
        guard lstat(updateRoot, &rootStat) == 0,
              (rootStat.st_mode & S_IFMT) == S_IFDIR,
              rootStat.st_uid == getuid() else {
            return 0
        }

        let fm = FileManager.default
        guard let entries = try? fm.contentsOfDirectory(atPath: updateRoot) else {
            return 0
        }

        var removedCount = 0
        let staleCutoff = Date().addingTimeInterval(-3600)
        for entry in entries {
            let fullPath = (updateRoot as NSString).appendingPathComponent(entry)
            var entryStat = stat()
            guard lstat(fullPath, &entryStat) == 0 else { continue }
            let isSymlink = (entryStat.st_mode & S_IFMT) == S_IFLNK
            if isSymlink { continue }

            if entry.hasPrefix("retired-") {
                try? fm.removeItem(atPath: fullPath)
                if !fm.fileExists(atPath: fullPath) {
                    removedCount += 1
                }
            } else if entry.hasPrefix("stage-") {
                let mtime = Date(timeIntervalSince1970: TimeInterval(entryStat.st_mtimespec.tv_sec))
                if mtime < staleCutoff {
                    try? fm.removeItem(atPath: fullPath)
                    if !fm.fileExists(atPath: fullPath) {
                        removedCount += 1
                    }
                }
            }
        }

        if let remaining = try? fm.contentsOfDirectory(atPath: updateRoot), remaining.isEmpty {
            try? fm.removeItem(atPath: updateRoot)
        }
        return removedCount
    }

    // MARK: - Private Staging Directories

    static func ensurePrivateUpdateRoot(forTargetAppPath targetAppPath: String) throws -> String {
        let parentDir = (targetAppPath as NSString).deletingLastPathComponent
        let updateRoot = (parentDir as NSString).appendingPathComponent(stagingDirName)

        var st = stat()
        if lstat(updateRoot, &st) == 0 {
            guard (st.st_mode & S_IFMT) == S_IFDIR, st.st_uid == getuid() else {
                throw AppUpdateError.stagingError("Unsafe update staging root at \(updateRoot)")
            }
            _ = chmod(updateRoot, 0o700)
            return updateRoot
        }

        if mkdir(updateRoot, 0o700) != 0 {
            throw AppUpdateError.stagingError("mkdir(\(updateRoot)) failed with errno \(errno)")
        }
        _ = chmod(updateRoot, 0o700)
        guard lstat(updateRoot, &st) == 0,
              (st.st_mode & S_IFMT) == S_IFDIR,
              st.st_uid == getuid() else {
            try? FileManager.default.removeItem(atPath: updateRoot)
            throw AppUpdateError.stagingError("Staging root verification failed for \(updateRoot)")
        }
        return updateRoot
    }

    static func createPrivateStagingDirectory(under parentPath: String? = nil) throws -> String {
        let baseDir = parentPath ?? FileManager.default.temporaryDirectory.path
        let dirName = "stage-\(ProcessInfo.processInfo.processIdentifier)-\(UUID().uuidString)"
        let path = (baseDir as NSString).appendingPathComponent(dirName)

        if mkdir(path, 0o700) != 0 {
            throw AppUpdateError.stagingError("mkdir(\(path)) failed with errno \(errno)")
        }
        if chmod(path, 0o700) != 0 {
            try? FileManager.default.removeItem(atPath: path)
            throw AppUpdateError.stagingError("chmod(0700, \(path)) failed with errno \(errno)")
        }

        var st = stat()
        guard lstat(path, &st) == 0,
              (st.st_mode & S_IFMT) == S_IFDIR,
              st.st_uid == getuid() else {
            try? FileManager.default.removeItem(atPath: path)
            throw AppUpdateError.stagingError("Staging directory ownership/type check failed for \(path)")
        }
        return path
    }

    // MARK: - Native URLSession Networking

    private func authTokenForApiUrl(_ apiUrl: URL) -> String? {
        if Self.isGitHubApiUrl(apiUrl) {
            return updaterEnv.humaGithubToken ?? updaterEnv.githubToken
        }
        if let host = apiUrl.host, Self.isLoopbackHost(host) {
            return updaterEnv.humaGithubToken
        }
        return nil
    }

    private func makeEphemeralSession(
        delegate: URLSessionDelegate,
        requestTimeout: TimeInterval,
        resourceTimeout: TimeInterval
    ) -> URLSession {
        let cfg = URLSessionConfiguration.ephemeral
        cfg.requestCachePolicy = .reloadIgnoringLocalCacheData
        cfg.urlCache = nil
        cfg.httpCookieStorage = nil
        cfg.httpShouldSetCookies = false
        cfg.timeoutIntervalForRequest = requestTimeout
        cfg.timeoutIntervalForResource = resourceTimeout
        return URLSession(configuration: cfg, delegate: delegate, delegateQueue: nil)
    }

    private func fetchDataSync(
        url: URL,
        label: String,
        headers: [String: String],
        timeout: TimeInterval,
        maxBytes: Int = 4 * 1024 * 1024
    ) throws -> (Data, HTTPURLResponse) {
        let initialUrl = try Self.validateUpdaterUrl(url.absoluteString, label: label)
        let delegate = SafeUpdaterURLSessionDelegate(label: label, maxRedirects: Self.maxRedirects)
        let session = makeEphemeralSession(
            delegate: delegate,
            requestTimeout: timeout,
            resourceTimeout: timeout
        )
        defer { session.finishTasksAndInvalidate() }

        var request = URLRequest(
            url: initialUrl,
            cachePolicy: .reloadIgnoringLocalCacheData,
            timeoutInterval: timeout
        )
        request.httpMethod = "GET"
        for (key, value) in headers {
            request.setValue(value, forHTTPHeaderField: key)
        }

        let sem = DispatchSemaphore(value: 0)
        let resultBox = ResultBox<Result<(Data, HTTPURLResponse), AppUpdateError>>()
        let taskIdBox = ResultBox<Int>()

        let task = session.dataTask(with: request) { data, response, error in
            let taskId = taskIdBox.get() ?? -1
            if let rejected = delegate.consumeRejectionError(for: taskId) {
                resultBox.set(.failure(rejected))
                sem.signal()
                return
            }
            if let error = error {
                resultBox.set(.failure(.networkError(error.localizedDescription)))
                sem.signal()
                return
            }
            guard let http = response as? HTTPURLResponse else {
                resultBox.set(.failure(.networkError("Missing HTTP response for \(label)")))
                sem.signal()
                return
            }
            if let finalUrl = http.url {
                do {
                    _ = try Self.validateUpdaterUrl(finalUrl.absoluteString, label: "redirected \(label)")
                    if initialUrl.scheme?.lowercased() == "https" && finalUrl.scheme?.lowercased() != "https" {
                        resultBox.set(.failure(.protocolDowngrade(from: initialUrl.absoluteString, to: finalUrl.absoluteString)))
                        sem.signal()
                        return
                    }
                } catch let err as AppUpdateError {
                    resultBox.set(.failure(err))
                    sem.signal()
                    return
                } catch {
                    resultBox.set(.failure(.insecureUrl(error.localizedDescription)))
                    sem.signal()
                    return
                }
            }
            let payload = data ?? Data()
            if payload.count > maxBytes {
                resultBox.set(.failure(.invalidMetadata("\(label) response exceeded maximum allowed size (\(maxBytes) bytes)")))
                sem.signal()
                return
            }
            resultBox.set(.success((payload, http)))
            sem.signal()
        }
        taskIdBox.set(task.taskIdentifier)
        task.resume()
        sem.wait()

        guard let outcome = resultBox.get() else {
            throw AppUpdateError.networkError("No result received for \(label)")
        }
        return try outcome.get()
    }

    @discardableResult
    private func downloadFileResilientSync(
        candidateUrls: [URL],
        to destinationPath: String,
        label: String,
        version: String,
        expectedTotalBytes: Int64?,
        headers: [String: String],
        cancellationToken: UpdateCancellationToken,
        onPhase: @escaping @Sendable (AppUpdateProgressPhase) -> Void
    ) throws -> Int {
        guard !candidateUrls.isEmpty else {
            throw AppUpdateError.networkError("No download URLs available for \(label)")
        }

        let partPath = destinationPath + ".part"
        let fm = FileManager.default
        let speedTracker = RollingSpeedTracker(windowSeconds: 3.0)
        let backoffs = updaterEnv.retryBackoffSeconds
        let maxAttempts = backoffs.count + 1
        var lastError: AppUpdateError = .networkError("Download failed for \(label)")

        for (candidateIdx, candidateUrl) in candidateUrls.enumerated() {
            let isFinalCandidate = (candidateIdx == candidateUrls.count - 1)
            let initialUrl = try Self.validateUpdaterUrl(candidateUrl.absoluteString, label: label)
            if candidateIdx > 0 {
                // Switching failover source (e.g. mirror -> direct GitHub): clear partial file for clean start
                try? fm.removeItem(atPath: partPath)
                speedTracker.reset()
            }

            var attempt = 1
            var rangeResetUsed = false
            while attempt <= maxAttempts {
                if cancellationToken.isCancelled {
                    try? fm.removeItem(atPath: partPath)
                    throw AppUpdateError.cancelled
                }

                var currentOffset: Int64 = 0
                var partStat = stat()
                if lstat(partPath, &partStat) == 0,
                   (partStat.st_mode & S_IFMT) == S_IFREG,
                   partStat.st_size > 0 {
                    currentOffset = Int64(partStat.st_size)
                }

                let sem = DispatchSemaphore(value: 0)
                let outcomeBox = ResultBox<StreamAttemptOutcome>()
                let delegate = StreamingDownloadDelegate(
                    label: label,
                    version: version,
                    partFilePath: partPath,
                    initialOffset: currentOffset,
                    expectedTotalHint: expectedTotalBytes,
                    stallTimeoutSeconds: updaterEnv.stallTimeoutSeconds,
                    attempt: attempt,
                    maxAttempts: maxAttempts,
                    speedTracker: speedTracker,
                    cancellationToken: cancellationToken,
                    onProgress: { snapshot in
                        onPhase(.downloading(snapshot))
                    },
                    onComplete: { outcome in
                        outcomeBox.set(outcome)
                        sem.signal()
                    }
                )

                // No fixed total resource timeout; idle stall watchdog handles hung streams cleanly
                let session = makeEphemeralSession(
                    delegate: delegate,
                    requestTimeout: max(updaterEnv.stallTimeoutSeconds + 5.0, 35.0),
                    resourceTimeout: 60 * 60 * 24
                )

                var request = URLRequest(
                    url: initialUrl,
                    cachePolicy: .reloadIgnoringLocalCacheData,
                    timeoutInterval: max(updaterEnv.stallTimeoutSeconds + 5.0, 35.0)
                )
                request.httpMethod = "GET"
                for (key, value) in headers {
                    request.setValue(value, forHTTPHeaderField: key)
                }
                if currentOffset > 0 {
                    request.setValue("bytes=\(currentOffset)-", forHTTPHeaderField: "Range")
                }

                let task = session.dataTask(with: request)
                delegate.attachTask(task)
                cancellationToken.setActiveTask(task)
                task.resume()
                sem.wait()
                cancellationToken.setActiveTask(nil)
                session.finishTasksAndInvalidate()

                guard let outcome = outcomeBox.get() else {
                    lastError = .networkError("No download outcome received for \(label)")
                    break
                }

                switch outcome {
                case .completed(let http, _):
                    if let finalUrl = http.url {
                        do {
                            _ = try Self.validateUpdaterUrl(finalUrl.absoluteString, label: "redirected \(label)")
                            if initialUrl.scheme?.lowercased() == "https" && finalUrl.scheme?.lowercased() != "https" {
                                throw AppUpdateError.protocolDowngrade(from: initialUrl.absoluteString, to: finalUrl.absoluteString)
                            }
                        } catch let err as AppUpdateError {
                            try? fm.removeItem(atPath: partPath)
                            if isFinalCandidate {
                                throw err
                            }
                            lastError = err
                            attempt = maxAttempts + 1
                            break
                        }
                    }
                    var finalStat = stat()
                    guard lstat(partPath, &finalStat) == 0,
                          (finalStat.st_mode & S_IFMT) == S_IFREG,
                          finalStat.st_size > 0 else {
                        try? fm.removeItem(atPath: partPath)
                        if isFinalCandidate {
                            throw AppUpdateError.emptyDownload(label)
                        }
                        lastError = .emptyDownload(label)
                        attempt = maxAttempts + 1
                        break
                    }
                    if fm.fileExists(atPath: destinationPath) {
                        try? fm.removeItem(atPath: destinationPath)
                    }
                    try fm.moveItem(atPath: partPath, toPath: destinationPath)
                    return candidateIdx

                case .rangeNotSatisfiable:
                    // HTTP 416 or invalid/mismatched 206 Content-Range: delete partial file and retry cleanly from byte 0
                    try? fm.removeItem(atPath: partPath)
                    speedTracker.reset()
                    lastError = .networkError("Invalid or unsatisfiable byte range response for \(label)")
                    if !rangeResetUsed {
                        rangeResetUsed = true
                        continue
                    }
                    attempt += 1

                case .retryableFailure(let err, let downloadedBytes):
                    lastError = err
                    if attempt < maxAttempts {
                        let delay = backoffs[min(attempt - 1, backoffs.count - 1)]
                        onPhase(.reconnecting(DownloadProgressSnapshot(
                            version: version,
                            bytesDownloaded: downloadedBytes,
                            totalBytes: expectedTotalBytes,
                            bytesPerSecond: 0,
                            attempt: attempt,
                            maxAttempts: maxAttempts
                        )))
                        if !cancellationToken.sleepInterruptibly(seconds: delay) {
                            try? fm.removeItem(atPath: partPath)
                            throw AppUpdateError.cancelled
                        }
                        attempt += 1
                    } else {
                        // Exhausted retries on this candidate URL -> try next failover candidate if any
                        attempt = maxAttempts + 1
                    }

                case .fatalFailure(let err):
                    if err == .cancelled {
                        try? fm.removeItem(atPath: partPath)
                        throw err
                    }
                    if case .protocolDowngrade = err {
                        try? fm.removeItem(atPath: partPath)
                        if isFinalCandidate {
                            throw err
                        }
                        lastError = err
                        attempt = maxAttempts + 1
                        break
                    }
                    if case .insecureUrl = err {
                        try? fm.removeItem(atPath: partPath)
                        if isFinalCandidate {
                            throw err
                        }
                        lastError = err
                        attempt = maxAttempts + 1
                        break
                    }
                    if case .tooManyRedirects = err {
                        try? fm.removeItem(atPath: partPath)
                        if isFinalCandidate {
                            throw err
                        }
                        lastError = err
                        attempt = maxAttempts + 1
                        break
                    }
                    lastError = err
                    attempt = maxAttempts + 1
                }
            }
        }

        try? fm.removeItem(atPath: partPath)
        throw lastError
    }

    // MARK: - Release Discovery (Dual Feed: latest.json + GitHub Releases API)

    static func validateReleaseUpgradeTarget(
        resolved: AppUpdateReleaseInfo,
        expectedVersion: String,
        currentVersion: String
    ) throws {
        let resolvedNorm = normalizeSemver(resolved.version)
        let expectedNorm = normalizeSemver(expectedVersion)
        let currentNorm = normalizeSemver(currentVersion)
        guard resolvedNorm == expectedNorm else {
            throw AppUpdateError.invalidMetadata(
                "Resolved release version '\(resolvedNorm)' does not match expected '\(expectedNorm)'"
            )
        }
        guard isVersionNewer(resolvedNorm, than: currentNorm) else {
            throw AppUpdateError.invalidMetadata(
                "Refusing to install version '\(resolvedNorm)' over current version '\(currentNorm)'"
            )
        }
    }

    static func parseLatestManifestData(
        _ data: Data,
        repo: String,
        manifestSourceUrl: URL,
        downloadBase: String? = nil
    ) throws -> AppUpdateReleaseInfo {
        let payload: LatestManifestPayload
        do {
            payload = try JSONDecoder().decode(LatestManifestPayload.self, from: data)
        } catch {
            throw AppUpdateError.invalidMetadata("Malformed latest.json payload: \(error.localizedDescription)")
        }

        if let schemaVersion = payload.schemaVersion, schemaVersion != 1 {
            throw AppUpdateError.invalidMetadata("Unsupported latest.json schemaVersion \(schemaVersion)")
        }

        let rawTag = payload.tag?.trimmingCharacters(in: .whitespacesAndNewlines)
        let rawVersion = payload.version?.trimmingCharacters(in: .whitespacesAndNewlines)
        let hasTag = (rawTag?.isEmpty == false)
        let hasVersion = (rawVersion?.isEmpty == false)
        guard hasTag || hasVersion else {
            throw AppUpdateError.invalidMetadata("latest.json missing valid SemVer version/tag")
        }
        if hasVersion, !isValidSemver(rawVersion!) {
            throw AppUpdateError.invalidMetadata("Invalid latest.json version '\(rawVersion!)'")
        }
        if hasTag, !isValidSemver(rawTag!) {
            throw AppUpdateError.invalidMetadata("Invalid latest.json tag '\(rawTag!)'")
        }

        let version = normalizeSemver(hasVersion ? rawVersion! : rawTag!)
        if hasTag, normalizeSemver(rawTag!) != version {
            throw AppUpdateError.invalidMetadata(
                "Mismatched latest.json version '\(version)' and tag '\(rawTag!)'"
            )
        }
        let tagName = hasTag ? rawTag! : "v\(version)"
        let name = (payload.name?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false)
            ? payload.name!.trimmingCharacters(in: .whitespacesAndNewlines)
            : "Huma \(tagName)"
        let publishedAt = (payload.publishedAt?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false)
            ? payload.publishedAt!.trimmingCharacters(in: .whitespacesAndNewlines)
            : nil

        let body: String
        if let rawNotes = payload.notes?.trimmingCharacters(in: .whitespacesAndNewlines), !rawNotes.isEmpty {
            body = rawNotes
        } else if let byLocale = payload.notesByLocale, !byLocale.isEmpty {
            var blocks: [String] = []
            if let en = byLocale["en"]?.trimmingCharacters(in: .whitespacesAndNewlines), !en.isEmpty {
                blocks.append("<!-- lang:en -->\n\(en)\n<!-- /lang:en -->")
            }
            if let zh = (byLocale["zh-CN"] ?? byLocale["zh"])?.trimmingCharacters(in: .whitespacesAndNewlines), !zh.isEmpty {
                blocks.append("<!-- lang:zh-CN -->\n\(zh)\n<!-- /lang:zh-CN -->")
            }
            body = blocks.joined(separator: "\n\n---\n\n")
        } else {
            body = ""
        }

        let encodedTag = tagName.addingPercentEncoding(withAllowedCharacters: Self.urlPathSegmentAllowed) ?? tagName
        let fallbackHtmlUrl = "https://github.com/\(repo)/releases/tag/\(encodedTag)"
        let htmlUrl: String
        if let candidate = payload.releaseUrl?.trimmingCharacters(in: .whitespacesAndNewlines),
           !candidate.isEmpty,
           (try? Self.validateUpdaterUrl(candidate, label: "release page")) != nil {
            htmlUrl = candidate
        } else {
            htmlUrl = fallbackHtmlUrl
        }

        var assets: [AppUpdateReleaseAsset] = []
        var manifestShaMap: [String: String] = [:]
        var sampleAssetParentBase: String? = nil

        for (rawName, info) in (payload.assets ?? [:]).sorted(by: { $0.key < $1.key }) {
            let assetName = rawName.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !assetName.isEmpty, !assetName.contains("/"), !assetName.contains("\\"),
                  assetName != ".", assetName != ".." else {
                continue
            }
            let assetUrl: String
            if let dlBase = downloadBase {
                guard let encoded = assetName.addingPercentEncoding(withAllowedCharacters: Self.urlPathSegmentAllowed) else {
                    continue
                }
                assetUrl = "\(dlBase)/\(encoded)"
            } else if let direct = info.url?.trimmingCharacters(in: .whitespacesAndNewlines), !direct.isEmpty {
                let validated = try Self.validateManifestAssetUrl(direct, assetName: assetName)
                assetUrl = validated.absoluteString
            } else {
                continue
            }
            if sampleAssetParentBase == nil,
               let parsed = URL(string: assetUrl) {
                sampleAssetParentBase = parsed.deletingLastPathComponent().absoluteString
                    .replacingOccurrences(of: #"/+$"#, with: "", options: .regularExpression)
            }
            if let sha = info.sha256?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(),
               sha.count == 64,
               sha.allSatisfy({ ($0 >= "0" && $0 <= "9") || ($0 >= "a" && $0 <= "f") }) {
                manifestShaMap[assetName] = sha
            }
            assets.append(
                AppUpdateReleaseAsset(
                    name: assetName,
                    browserDownloadUrl: assetUrl,
                    size: info.size ?? 0,
                    contentType: assetName.hasSuffix(".zip") ? "application/zip" : "application/octet-stream"
                )
            )
        }

        // Ensure checksums manifest URL (e.g. SHA256SUMS) is wired for fail-closed verification
        let isSafeChecksumsFilename: (String) -> Bool = { candidate in
            guard !candidate.isEmpty, candidate != ".", candidate != ".." else { return false }
            return candidate.unicodeScalars.allSatisfy { s in
                (s.value >= 0x30 && s.value <= 0x39)
                    || (s.value >= 0x41 && s.value <= 0x5A)
                    || (s.value >= 0x61 && s.value <= 0x7A)
                    || s == "." || s == "_" || s == "-"
            }
        }
        let rawChecksumFile = payload.checksumsFile?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let checksumFile = isSafeChecksumsFilename(rawChecksumFile)
            ? rawChecksumFile
            : Self.unifiedChecksumsAssetName
        if !assets.contains(where: { $0.name == checksumFile }),
           let encodedChecksum = checksumFile.addingPercentEncoding(withAllowedCharacters: Self.urlPathSegmentAllowed) {
            let baseForChecksums = downloadBase
                ?? sampleAssetParentBase
                ?? manifestSourceUrl.deletingLastPathComponent().absoluteString
                    .replacingOccurrences(of: #"/+$"#, with: "", options: .regularExpression)
            let checksumUrl = "\(baseForChecksums)/\(encodedChecksum)"
            if downloadBase == nil {
                _ = try Self.validateManifestAssetUrl(checksumUrl, assetName: checksumFile)
            }
            assets.append(
                AppUpdateReleaseAsset(
                    name: checksumFile,
                    browserDownloadUrl: checksumUrl,
                    size: 0,
                    contentType: "text/plain"
                )
            )
        }

        let isPrerelease = parseSemver(version)?.prerelease.isEmpty == false

        return AppUpdateReleaseInfo(
            tagName: tagName,
            version: version,
            name: name,
            body: body,
            publishedAt: publishedAt,
            htmlUrl: htmlUrl,
            prerelease: isPrerelease,
            assets: assets,
            manifestAssetSha256: manifestShaMap,
            checksumsFile: checksumFile
        )
    }

    private func fetchReleaseFromStaticManifest(
        url: URL,
        repo: String,
        downloadBase: String?,
        timeout: TimeInterval
    ) throws -> AppUpdateReleaseInfo {
        let headers = [
            "Accept": "application/json",
            "User-Agent": "Huma.app/\(config.currentVersion)",
        ]
        let (data, http) = try fetchDataSync(
            url: url,
            label: "latest.json manifest",
            headers: headers,
            timeout: timeout
        )
        guard (200...299).contains(http.statusCode) else {
            throw AppUpdateError.httpError(
                statusCode: http.statusCode,
                detail: HTTPURLResponse.localizedString(forStatusCode: http.statusCode),
                url: url.absoluteString
            )
        }
        return try Self.parseLatestManifestData(
            data,
            repo: repo,
            manifestSourceUrl: http.url ?? url,
            downloadBase: downloadBase
        )
    }

    private func fetchReleaseFromGitHubApi(
        tag: String?,
        repo: String,
        trimmedBase: String,
        apiBaseUrl: URL,
        downloadBase: String?,
        timeout: TimeInterval
    ) throws -> AppUpdateReleaseInfo {
        let endpointString: String
        if let tag = tag?.trimmingCharacters(in: .whitespacesAndNewlines), !tag.isEmpty {
            guard isValidSemver(tag),
                  !tag.contains("/"),
                  !tag.contains("\\"),
                  let encodedTag = tag.addingPercentEncoding(withAllowedCharacters: Self.urlPathSegmentAllowed) else {
                throw AppUpdateError.invalidMetadata("Invalid release tag '\(tag)': expected valid SemVer tag")
            }
            endpointString = "\(trimmedBase)/repos/\(repo)/releases/tags/\(encodedTag)"
        } else {
            endpointString = "\(trimmedBase)/repos/\(repo)/releases/latest"
        }
        let endpointUrl = try Self.validateUpdaterUrl(endpointString, label: "release endpoint")

        var headers: [String: String] = [
            "Accept": "application/vnd.github+json",
            "User-Agent": "Huma.app/\(config.currentVersion)",
        ]
        if let token = authTokenForApiUrl(apiBaseUrl), !token.isEmpty {
            headers["Authorization"] = "Bearer \(token)"
        }

        let (data, http) = try fetchDataSync(
            url: endpointUrl,
            label: "release metadata",
            headers: headers,
            timeout: timeout
        )

        if !(200...299).contains(http.statusCode) {
            let apiMessage = (try? JSONDecoder().decode(GitHubErrorPayload.self, from: data))?.message?
                .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            throw AppUpdateError.httpError(
                statusCode: http.statusCode,
                detail: apiMessage,
                url: endpointUrl.absoluteString
            )
        }

        let payload: GitHubReleasePayload
        do {
            payload = try JSONDecoder().decode(GitHubReleasePayload.self, from: data)
        } catch {
            throw AppUpdateError.invalidMetadata("Malformed JSON payload: \(error.localizedDescription)")
        }

        guard let rawTag = payload.tag_name?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawTag.isEmpty else {
            throw AppUpdateError.invalidMetadata("Missing tag_name in GitHub release payload")
        }

        guard isValidSemver(rawTag) else {
            throw AppUpdateError.invalidMetadata("Release tag '\(rawTag)' is not a valid SemVer string")
        }

        let version = normalizeSemver(rawTag)
        let releaseName = (payload.name?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false)
            ? payload.name!.trimmingCharacters(in: .whitespacesAndNewlines)
            : rawTag
        let body = payload.body ?? ""
        let publishedAt = (payload.published_at?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false)
            ? payload.published_at!.trimmingCharacters(in: .whitespacesAndNewlines)
            : nil

        let encodedTagForHtml = rawTag.addingPercentEncoding(withAllowedCharacters: Self.urlPathSegmentAllowed) ?? rawTag
        let fallbackHtmlUrl = "https://github.com/\(repo)/releases/tag/\(encodedTagForHtml)"
        let htmlUrl: String
        if let candidate = payload.html_url?.trimmingCharacters(in: .whitespacesAndNewlines),
           !candidate.isEmpty,
           (try? Self.validateUpdaterUrl(candidate, label: "release page")) != nil {
            htmlUrl = candidate
        } else {
            htmlUrl = fallbackHtmlUrl
        }

        var assets: [AppUpdateReleaseAsset] = []
        for item in payload.assets ?? [] {
            guard let name = item.name?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !name.isEmpty else {
                continue
            }
            let originalDownloadUrl = item.browser_download_url?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let downloadUrl: String
            if let dlBase = downloadBase {
                guard !name.contains("/"), !name.contains("\\"), name != ".", name != "..",
                      let encodedAsset = name.addingPercentEncoding(withAllowedCharacters: Self.urlPathSegmentAllowed) else {
                    continue
                }
                downloadUrl = "\(dlBase)/\(encodedAsset)"
            } else {
                downloadUrl = originalDownloadUrl
            }
            guard !downloadUrl.isEmpty else { continue }
            assets.append(
                AppUpdateReleaseAsset(
                    name: name,
                    browserDownloadUrl: downloadUrl,
                    size: item.size ?? 0,
                    contentType: item.content_type ?? "application/octet-stream"
                )
            )
        }

        return AppUpdateReleaseInfo(
            tagName: rawTag,
            version: version,
            name: releaseName,
            body: body,
            publishedAt: publishedAt,
            htmlUrl: htmlUrl,
            prerelease: payload.prerelease ?? false,
            assets: assets
        )
    }

    func fetchRelease(tag: String? = nil, timeout: TimeInterval = 20.0) throws -> AppUpdateReleaseInfo {
        let repo = try Self.validateRepoSlug(updaterEnv.repo)
        let trimmedBase = updaterEnv.apiBase.trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: #"/+$"#, with: "", options: .regularExpression)
        let apiBaseUrl = try Self.validateUpdaterUrl(trimmedBase, label: "releases API base")

        var normalizedDownloadBase: String? = nil
        if let rawDlBase = updaterEnv.downloadBase {
            let trimmedDl = rawDlBase.trimmingCharacters(in: .whitespacesAndNewlines)
                .replacingOccurrences(of: #"/+$"#, with: "", options: .regularExpression)
            if !trimmedDl.isEmpty {
                _ = try Self.validateUpdaterUrl(trimmedDl, label: "releases download base")
                normalizedDownloadBase = trimmedDl
            }
        }

        // Validate explicit tag upfront before any feed request (P1 #4 path traversal guard)
        let validatedTag: String?
        if let rawTag = tag?.trimmingCharacters(in: .whitespacesAndNewlines), !rawTag.isEmpty {
            guard isValidSemver(rawTag),
                  !rawTag.contains("/"),
                  !rawTag.contains("\\") else {
                throw AppUpdateError.invalidMetadata("Invalid release tag '\(rawTag)': expected valid SemVer tag")
            }
            validatedTag = rawTag
        } else {
            validatedTag = nil
        }

        // 1. Direct static manifest override (testing or custom feed)
        if let explicitManifest = updaterEnv.latestManifestUrl, !explicitManifest.isEmpty {
            let manifestUrl = try Self.validateUpdaterUrl(explicitManifest, label: "latest.json manifest")
            return try fetchReleaseFromStaticManifest(
                url: manifestUrl,
                repo: repo,
                downloadBase: normalizedDownloadBase,
                timeout: timeout
            )
        }

        // 2. Default GitHub production mode: try rate-limit-free static latest.json FIRST,
        //    falling back seamlessly to GitHub Releases API (e.g. for legacy v0.2.6 without latest.json).
        if !updaterEnv.isCustomApiBase {
            let manifestString: String
            if let t = validatedTag,
               let encodedTag = t.addingPercentEncoding(withAllowedCharacters: Self.urlPathSegmentAllowed) {
                manifestString = "https://github.com/\(repo)/releases/download/\(encodedTag)/latest.json"
            } else {
                manifestString = "https://github.com/\(repo)/releases/latest/download/latest.json"
            }
            if let manifestUrl = try? Self.validateUpdaterUrl(manifestString, label: "latest.json manifest"),
               let staticRelease = try? fetchReleaseFromStaticManifest(
                   url: manifestUrl,
                   repo: repo,
                   downloadBase: normalizedDownloadBase,
                   timeout: min(timeout, 12.0)
               ) {
                return staticRelease
            }

            return try fetchReleaseFromGitHubApi(
                tag: validatedTag,
                repo: repo,
                trimmedBase: trimmedBase,
                apiBaseUrl: apiBaseUrl,
                downloadBase: normalizedDownloadBase,
                timeout: timeout
            )
        }

        // 3. Custom API base (e.g. hermetic test server): query GitHub Releases API first,
        //    falling back to `<apiBase>/releases/latest/download/latest.json` on 403/429 rate-limit.
        do {
            return try fetchReleaseFromGitHubApi(
                tag: validatedTag,
                repo: repo,
                trimmedBase: trimmedBase,
                apiBaseUrl: apiBaseUrl,
                downloadBase: normalizedDownloadBase,
                timeout: timeout
            )
        } catch let apiError as AppUpdateError {
            if case .httpError(let statusCode, _, _) = apiError,
               (statusCode == 403 || statusCode == 429) {
                let fallbackManifestStr: String
                if let t = validatedTag,
                   let encodedTag = t.addingPercentEncoding(withAllowedCharacters: Self.urlPathSegmentAllowed) {
                    fallbackManifestStr = "\(trimmedBase)/releases/download/\(encodedTag)/latest.json"
                } else {
                    fallbackManifestStr = "\(trimmedBase)/releases/latest/download/latest.json"
                }
                if let fallbackUrl = try? Self.validateUpdaterUrl(fallbackManifestStr, label: "fallback latest.json"),
                   let manifestRelease = try? fetchReleaseFromStaticManifest(
                       url: fallbackUrl,
                       repo: repo,
                       downloadBase: normalizedDownloadBase,
                       timeout: timeout
                   ) {
                    return manifestRelease
                }
            }
            throw apiError
        }
    }

    func checkForUpdates(
        locale: AppLocale,
        writeCache: Bool = true,
        timeout: TimeInterval = 20.0
    ) throws -> AppUpdateCheckResult {
        let release = try fetchRelease(tag: nil, timeout: timeout)
        if writeCache {
            try? Self.writeUpdateCacheAtomically(
                release: release,
                to: config.updateCachePath,
                locale: locale
            )
        }
        let currentNormalized = normalizeSemver(config.currentVersion)
        let updateAvailable = isVersionNewer(release.version, than: currentNormalized)
        let localizedNotes = Self.extractLocalizedReleaseNotes(release.body, locale: locale)
        let highlights = Self.extractReleaseHighlights(release.body, maxBullets: 3, locale: locale)

        return AppUpdateCheckResult(
            currentVersion: currentNormalized,
            release: release,
            updateAvailable: updateAvailable,
            localizedNotes: localizedNotes,
            highlights: highlights
        )
    }

    // MARK: - Fail-Closed Download, Verification & Background Staging

    private func fetchExpectedSha256(
        release: AppUpdateReleaseInfo,
        targetAssetName: String,
        headers: [String: String]
    ) throws -> String {
        // Security invariant: NEVER route integrity metadata (SHA256SUMS / checksums-macos-app.txt /
        // custom manifest checksumsFile) through third-party download mirrors — always fetch directly
        // from canonical GitHub (or explicit test downloadBase).
        var preferredNames: [String] = []
        if let customChecksums = release.checksumsFile?.trimmingCharacters(in: .whitespacesAndNewlines),
           !customChecksums.isEmpty {
            preferredNames.append(customChecksums)
        }
        preferredNames.append(Self.unifiedChecksumsAssetName)
        preferredNames.append(Self.legacyChecksumsAssetName)

        var seenNames = Set<String>()
        var checksumCandidates: [AppUpdateReleaseAsset] = []
        for name in preferredNames {
            guard seenNames.insert(name).inserted else { continue }
            if let asset = release.assets.first(where: { $0.name == name }) {
                checksumCandidates.append(asset)
            }
        }

        guard !checksumCandidates.isEmpty else {
            throw AppUpdateError.missingChecksumFile("\(Self.unifiedChecksumsAssetName) / \(Self.legacyChecksumsAssetName)")
        }

        var lastError: AppUpdateError? = nil
        for candidate in checksumCandidates {
            let directUrl = try Self.validateUpdaterUrl(candidate.browserDownloadUrl, label: candidate.name)
            do {
                let (data, http) = try fetchDataSync(
                    url: directUrl,
                    label: candidate.name,
                    headers: headers,
                    timeout: 30.0,
                    maxBytes: Self.maxChecksumsFileBytes
                )
                guard (200...299).contains(http.statusCode) else {
                    lastError = .httpError(
                        statusCode: http.statusCode,
                        detail: HTTPURLResponse.localizedString(forStatusCode: http.statusCode),
                        url: directUrl.absoluteString
                    )
                    continue
                }
                guard let checksumText = String(data: data, encoding: .utf8),
                      !checksumText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                    lastError = .emptyDownload(candidate.name)
                    continue
                }
                let checksums = Self.parseChecksumsFile(checksumText)
                if let expectedSha256 = checksums[targetAssetName] {
                    // Defense-in-depth: if latest.json also specified a sha256, both must agree
                    if let manifestSha = release.manifestAssetSha256[targetAssetName],
                       manifestSha != expectedSha256 {
                        throw AppUpdateError.checksumMismatch(expected: expectedSha256, actual: manifestSha)
                    }
                    return expectedSha256
                }
                lastError = .missingChecksumEntry(assetName: targetAssetName)
            } catch let err as AppUpdateError {
                if case .protocolDowngrade = err { throw err }
                if case .insecureUrl = err { throw err }
                if case .tooManyRedirects = err { throw err }
                if case .checksumMismatch = err { throw err }
                lastError = err
            }
        }

        throw lastError ?? AppUpdateError.missingChecksumEntry(assetName: targetAssetName)
    }

    func stageAndVerifyUpdate(
        release: AppUpdateReleaseInfo,
        targetBundleURL: URL,
        targetAssetName: String = AppUpdater.targetZipAssetName,
        mirrorUrl: String? = nil,
        cancellationToken: UpdateCancellationToken = UpdateCancellationToken(),
        onProgress: @escaping @Sendable (AppUpdateProgressPhase) -> Void
    ) throws -> StagedAppUpdate {
        let targetAppPath: String
        switch Self.validateTargetBundleUpdatable(targetBundleURL) {
        case .success(let validatedPath):
            targetAppPath = validatedPath
        case .failure(let err):
            throw err
        }

        guard let zipAsset = release.assets.first(where: { $0.name == targetAssetName }) else {
            throw AppUpdateError.missingArchAsset(targetAssetName)
        }

        let effectiveMirror = mirrorUrl ?? effectiveMirrorUrl()
        let directZipUrl = try Self.validateUpdaterUrl(zipAsset.browserDownloadUrl, label: targetAssetName)
        var candidateZipUrls: [URL] = []
        if let mirrored = Self.applyMirrorPrefix(to: directZipUrl.absoluteString, mirror: effectiveMirror) {
            candidateZipUrls.append(mirrored)
        }
        candidateZipUrls.append(directZipUrl)

        let baseHeaders = ["User-Agent": "Huma.app/\(config.currentVersion)"]

        // 1. Fail-closed checksum manifest download & lookup (ALWAYS direct from canonical GitHub, never mirror)
        let expectedSha256 = try fetchExpectedSha256(
            release: release,
            targetAssetName: targetAssetName,
            headers: baseHeaders
        )

        if cancellationToken.isCancelled {
            throw AppUpdateError.cancelled
        }

        // 2. Prepare same-volume private 0700 staging area `<parentDir>/.huma-update/stage-...`
        let updateRoot = try Self.ensurePrivateUpdateRoot(forTargetAppPath: targetAppPath)
        let workDir = try Self.createPrivateStagingDirectory(under: updateRoot)
        defer {
            // Always clean up the temporary zip + extract work directory
            try? FileManager.default.removeItem(atPath: workDir)
        }

        let zipPath = (workDir as NSString).appendingPathComponent(targetAssetName)
        let extractDir = (workDir as NSString).appendingPathComponent("extracted")
        try FileManager.default.createDirectory(atPath: extractDir, withIntermediateDirectories: true)

        // 3. Resilient download with 30s idle stall watchdog, Range resume, retries & mirror failover
        let expectedSize: Int64? = zipAsset.size > 0 ? zipAsset.size : nil
        onProgress(.downloading(DownloadProgressSnapshot(
            version: release.version,
            bytesDownloaded: 0,
            totalBytes: expectedSize,
            bytesPerSecond: 0,
            attempt: 1,
            maxAttempts: updaterEnv.retryBackoffSeconds.count + 1
        )))

        let winningCandidateIdx = try downloadFileResilientSync(
            candidateUrls: candidateZipUrls,
            to: zipPath,
            label: targetAssetName,
            version: release.version,
            expectedTotalBytes: expectedSize,
            headers: baseHeaders,
            cancellationToken: cancellationToken,
            onPhase: onProgress
        )

        if cancellationToken.isCancelled {
            throw AppUpdateError.cancelled
        }

        // 4. Streaming SHA-256 verification via CryptoKit.SHA256
        //    If a third-party mirror returned an HTTP 200 corrupt/HTML page, automatically retry once directly from GitHub.
        onProgress(.verifying(version: release.version))
        var actualSha256 = try Self.computeStreamingSha256(fileURL: URL(fileURLWithPath: zipPath))
        if actualSha256 != expectedSha256 && winningCandidateIdx < candidateZipUrls.count - 1 {
            try? FileManager.default.removeItem(atPath: zipPath)
            try? FileManager.default.removeItem(atPath: zipPath + ".part")
            onProgress(.downloading(DownloadProgressSnapshot(
                version: release.version,
                bytesDownloaded: 0,
                totalBytes: expectedSize,
                bytesPerSecond: 0,
                attempt: 1,
                maxAttempts: updaterEnv.retryBackoffSeconds.count + 1
            )))
            _ = try downloadFileResilientSync(
                candidateUrls: [directZipUrl],
                to: zipPath,
                label: targetAssetName,
                version: release.version,
                expectedTotalBytes: expectedSize,
                headers: baseHeaders,
                cancellationToken: cancellationToken,
                onPhase: onProgress
            )
            if cancellationToken.isCancelled {
                throw AppUpdateError.cancelled
            }
            onProgress(.verifying(version: release.version))
            actualSha256 = try Self.computeStreamingSha256(fileURL: URL(fileURLWithPath: zipPath))
        }
        guard actualSha256 == expectedSha256 else {
            throw AppUpdateError.checksumMismatch(expected: expectedSha256, actual: actualSha256)
        }

        if cancellationToken.isCancelled {
            throw AppUpdateError.cancelled
        }

        // 5. Extract via /usr/bin/ditto -xk
        onProgress(.unpacking(version: release.version))
        let dittoRes = runProcessSync(
            executablePath: "/usr/bin/ditto",
            arguments: ["-xk", zipPath, extractDir],
            environment: ProcessInfo.processInfo.environment
        )
        if dittoRes.0 != 0 {
            let detail = dittoRes.2.trimmingCharacters(in: .whitespacesAndNewlines)
            throw AppUpdateError.extractionFailed(
                detail.isEmpty ? "ditto exited with status \(dittoRes.0)" : detail
            )
        }

        let extractedAppPath = (extractDir as NSString).appendingPathComponent("Huma.app")

        // 6. Strict staged bundle & signature validation while named Huma.app
        try Self.validateStagedAppBundle(
            at: extractedAppPath,
            expectedVersion: release.version,
            expectedBundleIdentifier: AppConfig.bundleIdentifier,
            verifyCodesign: true
        )

        // 7. Best-effort strip quarantine extended attribute
        if FileManager.default.isExecutableFile(atPath: "/usr/bin/xattr") {
            _ = runProcessSync(
                executablePath: "/usr/bin/xattr",
                arguments: ["-dr", "com.apple.quarantine", extractedAppPath],
                environment: ProcessInfo.processInfo.environment
            )
        }

        // 8. Stage unpacked bundle at non-.app `<parentDir>/.huma-update/payload` & unregister from LaunchServices
        let payloadPath = (updateRoot as NSString).appendingPathComponent(Self.stagedPayloadName)
        let fm = FileManager.default
        if fm.fileExists(atPath: payloadPath) {
            try fm.removeItem(atPath: payloadPath)
        }
        try fm.moveItem(atPath: extractedAppPath, toPath: payloadPath)
        Self.unregisterFromLaunchServicesBestEffort(updateRoot)

        let staged = StagedAppUpdate(
            release: release,
            targetAppPath: targetAppPath,
            stagedAppPath: payloadPath,
            stagingRootPath: updateRoot,
            assetName: targetAssetName,
            sha256: actualSha256
        )
        onProgress(.readyToRestart(staged))
        return staged
    }

    // MARK: - CLI Sync, Daemon Handoff & Detached Atomic Swap Helper

    func syncInstalledCliBestEffort(stagedAppPath: String, localCliPath: String? = nil) -> Bool {
        let targetCli = localCliPath ?? config.localCliPath
        var st = stat()
        guard lstat(targetCli, &st) == 0 else {
            return false
        }

        let contentsDir = (stagedAppPath as NSString).appendingPathComponent("Contents")
        let resourcesDir = (contentsDir as NSString).appendingPathComponent("Resources")
        let resourcesBinDir = (resourcesDir as NSString).appendingPathComponent("bin")
        let stagedBundledCli = (resourcesBinDir as NSString).appendingPathComponent("huma")

        for dirPath in [stagedAppPath, contentsDir, resourcesDir, resourcesBinDir] {
            var dirStat = stat()
            guard lstat(dirPath, &dirStat) == 0,
                  (dirStat.st_mode & S_IFMT) == S_IFDIR else {
                return false
            }
        }

        var cliStat = stat()
        guard lstat(stagedBundledCli, &cliStat) == 0,
              (cliStat.st_mode & S_IFMT) == S_IFREG,
              FileManager.default.isExecutableFile(atPath: stagedBundledCli) else {
            return false
        }
        do {
            try installBundledCliAtomically(from: stagedBundledCli, to: targetCli)
            return true
        } catch {
            return false
        }
    }

    @discardableResult
    func stopRunningDaemonForUpdateHandoff() -> Bool {
        let daemonState = decodeJsonFile(config.daemonStatePath, as: DaemonStateModel.self)
        guard let pid = readPidFromFile(config.daemonPidPath) ?? daemonState?.pid,
              isPidAlive(pid) else {
            return false
        }
        let bin = config.resolvedHumaBin()
        let args = config.humaArguments(["daemon", "stop", "--json"])
        let env = config.subprocessEnvironment(forBin: bin)
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: bin)
        proc.arguments = args
        proc.environment = env
        proc.standardInput = FileHandle.nullDevice
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.nullDevice
        do {
            try proc.run()
            let deadline = Date().addingTimeInterval(5.0)
            while proc.isRunning && Date() < deadline {
                usleep(50_000)
            }
            if proc.isRunning {
                proc.terminate()
            }
            return true
        } catch {
            return false
        }
    }

    func restartDaemonBestEffort() {
        let bin = config.resolvedHumaBin()
        let args = config.humaArguments(["daemon", "start", "--json"])
        let env = config.subprocessEnvironment(forBin: bin)
        runProcessInBackground(executablePath: bin, arguments: args, environment: env) { _, _, _ in }
    }

    @discardableResult
    static func spawnAtomicSwapHelper(
        currentPid: Int32,
        targetAppPath: String,
        stagedAppPath: String,
        stagingRootPath: String,
        relaunchLogPath: String = "",
        relaunch: Bool = true
    ) throws -> pid_t {
        var argStrings = [
            "/bin/sh",
            "-c",
            swapHelperScript,
            "huma-self-update",
            String(currentPid),
            targetAppPath,
            stagedAppPath,
            stagingRootPath,
            relaunchLogPath,
        ]
        if !relaunch {
            argStrings.append("--no-relaunch")
        }

        // Create fd-3 readiness handshake pipe so parent waits until helper is live in its own session
        var pipeFds: [Int32] = [-1, -1]
        guard pipe(&pipeFds) == 0 else {
            throw AppUpdateError.swapLaunchFailed("pipe() failed with errno \(errno)")
        }
        let readFd = pipeFds[0]
        var writeFd = pipeFds[1]
        defer {
            if readFd >= 0 { close(readFd) }
            if writeFd >= 0 { close(writeFd) }
        }
        guard fcntl(readFd, F_SETFD, FD_CLOEXEC) == 0 else {
            let err = errno
            throw AppUpdateError.swapLaunchFailed("fcntl(readFd, F_SETFD, FD_CLOEXEC) failed with errno \(err)")
        }
        guard fcntl(writeFd, F_SETFD, FD_CLOEXEC) == 0 else {
            let err = errno
            throw AppUpdateError.swapLaunchFailed("fcntl(writeFd, F_SETFD, FD_CLOEXEC) failed with errno \(err)")
        }
        if writeFd <= 3 {
            let moved = fcntl(writeFd, F_DUPFD_CLOEXEC, 4)
            let dupErr = errno
            close(writeFd)
            writeFd = -1
            guard moved >= 4 else {
                throw AppUpdateError.swapLaunchFailed("fcntl(F_DUPFD_CLOEXEC) failed with errno \(dupErr)")
            }
            writeFd = moved
        }

        // Spawn via posix_spawn with POSIX_SPAWN_SETSID | POSIX_SPAWN_CLOEXEC_DEFAULT so the
        // swap helper lives in its own session & PGID and survives launchd cleanup even under
        // legacy v0.2.5/v0.2.6 LaunchAgent plists lacking AbandonProcessGroup.
        var attr: posix_spawnattr_t?
        let attrInitRc = posix_spawnattr_init(&attr)
        guard attrInitRc == 0 else {
            throw AppUpdateError.swapLaunchFailed("posix_spawnattr_init failed with errno \(attrInitRc)")
        }
        defer { posix_spawnattr_destroy(&attr) }

        let spawnFlags = Int16(POSIX_SPAWN_SETSID | POSIX_SPAWN_CLOEXEC_DEFAULT)
        let setFlagsRc = posix_spawnattr_setflags(&attr, spawnFlags)
        guard setFlagsRc == 0 else {
            throw AppUpdateError.swapLaunchFailed("posix_spawnattr_setflags failed with errno \(setFlagsRc)")
        }

        var fileActions: posix_spawn_file_actions_t?
        let faInitRc = posix_spawn_file_actions_init(&fileActions)
        guard faInitRc == 0 else {
            throw AppUpdateError.swapLaunchFailed("posix_spawn_file_actions_init failed with errno \(faInitRc)")
        }
        defer { posix_spawn_file_actions_destroy(&fileActions) }

        let openSpecs: [(Int32, Int32)] = [
            (STDIN_FILENO, O_RDONLY),
            (STDOUT_FILENO, O_WRONLY),
            (STDERR_FILENO, O_WRONLY),
        ]
        for (fd, oflag) in openSpecs {
            let rc = posix_spawn_file_actions_addopen(&fileActions, fd, "/dev/null", oflag, 0)
            guard rc == 0 else {
                throw AppUpdateError.swapLaunchFailed("posix_spawn_file_actions_addopen(fd \(fd)) failed with errno \(rc)")
            }
        }
        let dupRc = posix_spawn_file_actions_adddup2(&fileActions, writeFd, 3)
        guard dupRc == 0 else {
            throw AppUpdateError.swapLaunchFailed("posix_spawn_file_actions_adddup2(fd 3) failed with errno \(dupRc)")
        }

        var argv: [UnsafeMutablePointer<CChar>?] = argStrings.map { strdup($0) }
        argv.append(nil)
        defer {
            for ptr in argv {
                free(ptr)
            }
        }

        let envStrings = ProcessInfo.processInfo.environment.map { "\($0.key)=\($0.value)" }
        var envp: [UnsafeMutablePointer<CChar>?] = envStrings.map { strdup($0) }
        envp.append(nil)
        defer {
            for ptr in envp {
                free(ptr)
            }
        }

        var childPid: pid_t = 0
        let spawnRc = posix_spawn(&childPid, "/bin/sh", &fileActions, &attr, &argv, &envp)
        guard spawnRc == 0, childPid > 0 else {
            throw AppUpdateError.swapLaunchFailed("posix_spawn(/bin/sh) failed with errno \(spawnRc)")
        }

        // Close parent's copy of writeFd so readFd sees EOF immediately if child dies early
        close(writeFd)
        writeFd = -1

        // Wait up to 3 seconds for "READY\n" handshake over fd 3
        var pfd = pollfd(fd: readFd, events: Int16(POLLIN), revents: 0)
        var readyBuffer = Data()
        let deadline = Date().addingTimeInterval(3.0)
        while Date() < deadline {
            let remainingMs = max(1, Int32(deadline.timeIntervalSinceNow * 1000.0))
            let pollRc = poll(&pfd, 1, remainingMs)
            if pollRc < 0 {
                if errno == EINTR { continue }
                break
            }
            if pollRc == 0 {
                break
            }
            var chunk = [UInt8](repeating: 0, count: 64)
            let n = read(readFd, &chunk, chunk.count)
            if n > 0 {
                readyBuffer.append(contentsOf: chunk[0..<n])
                if let text = String(data: readyBuffer, encoding: .utf8), text.contains("READY") {
                    return childPid
                }
            } else {
                break
            }
        }

        _ = kill(childPid, SIGKILL)
        var killStatus: Int32 = 0
        while waitpid(childPid, &killStatus, 0) < 0 && errno == EINTR {}
        throw AppUpdateError.swapLaunchFailed("Detached swap helper (pid \(childPid)) failed fd-3 readiness handshake")
    }
}
