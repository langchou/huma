import CryptoKit
import Darwin
import Foundation

// MARK: - Update Models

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
}

struct AppUpdateCheckResult: Sendable, Equatable {
    let currentVersion: String
    let release: AppUpdateReleaseInfo
    let updateAvailable: Bool
    let localizedNotes: String
    let highlights: [String]
}

enum AppUpdateProgressPhase: Sendable, Equatable {
    case checking
    case downloading(version: String, progress: Double?)
    case verifying(version: String)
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

// MARK: - Redirect Policy & URLSession Delegate

enum AppUpdaterRedirectDecision: Equatable, Sendable {
    case allow(URLRequest)
    case reject(AppUpdateError)
}

private final class SafeUpdaterURLSessionDelegate: NSObject, URLSessionTaskDelegate, URLSessionDownloadDelegate, @unchecked Sendable {
    private let lock = NSLock()
    private let label: String
    private let maxRedirects: Int
    private var redirectCounts: [Int: Int] = [:]
    private var rejectionErrors: [Int: AppUpdateError] = [:]
    private var downloadDestinationPath: String?
    private var downloadMoveError: AppUpdateError?
    private var downloadCompletion: (@Sendable (Result<HTTPURLResponse, AppUpdateError>) -> Void)?
    private var progressHandler: (@Sendable (Double?) -> Void)?
    private var lastReportedPercent: Int = -1
    private var lastProgressTimestamp: TimeInterval = 0

    init(label: String, maxRedirects: Int = AppUpdater.maxRedirects) {
        self.label = label
        self.maxRedirects = maxRedirects
        super.init()
    }

    func configureDownload(
        destinationPath: String,
        onProgress: @escaping @Sendable (Double?) -> Void,
        onComplete: @escaping @Sendable (Result<HTTPURLResponse, AppUpdateError>) -> Void
    ) {
        lock.lock()
        downloadDestinationPath = destinationPath
        downloadMoveError = nil
        progressHandler = onProgress
        downloadCompletion = onComplete
        lastReportedPercent = -1
        lastProgressTimestamp = 0
        lock.unlock()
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

    func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didWriteData bytesWritten: Int64,
        totalBytesWritten: Int64,
        totalBytesExpectedToWrite: Int64
    ) {
        let now = Date().timeIntervalSinceReferenceDate
        let handler: (@Sendable (Double?) -> Void)?
        let progressValue: Double?
        let shouldEmit: Bool

        lock.lock()
        handler = progressHandler
        if totalBytesExpectedToWrite > 0 {
            let fraction = min(1.0, max(0.0, Double(totalBytesWritten) / Double(totalBytesExpectedToWrite)))
            let pct = Int((fraction * 100.0).rounded())
            progressValue = fraction
            if pct != lastReportedPercent && (now - lastProgressTimestamp >= 0.08 || pct == 100 || lastReportedPercent < 0) {
                lastReportedPercent = pct
                lastProgressTimestamp = now
                shouldEmit = true
            } else {
                shouldEmit = false
            }
        } else {
            progressValue = nil
            if now - lastProgressTimestamp >= 0.25 || lastProgressTimestamp == 0 {
                lastProgressTimestamp = now
                shouldEmit = true
            } else {
                shouldEmit = false
            }
        }
        lock.unlock()

        if shouldEmit {
            handler?(progressValue)
        }
    }

    func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didFinishDownloadingTo location: URL
    ) {
        lock.lock()
        let destPath = downloadDestinationPath
        let existingRejection = rejectionErrors[downloadTask.taskIdentifier]
        lock.unlock()

        if existingRejection != nil {
            return
        }

        if let httpResponse = downloadTask.response as? HTTPURLResponse,
           !(200...299).contains(httpResponse.statusCode) {
            return
        }

        guard let destinationPath = destPath else {
            lock.lock()
            downloadMoveError = .stagingError("Missing download destination path")
            lock.unlock()
            return
        }

        let fm = FileManager.default
        let destURL = URL(fileURLWithPath: destinationPath)
        do {
            if fm.fileExists(atPath: destinationPath) {
                try fm.removeItem(atPath: destinationPath)
            }
            try fm.moveItem(at: location, to: destURL)
        } catch {
            lock.lock()
            downloadMoveError = .stagingError(error.localizedDescription)
            lock.unlock()
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: (any Error)?) {
        let taskId = task.taskIdentifier
        lock.lock()
        guard let finish = downloadCompletion else {
            lock.unlock()
            return
        }
        downloadCompletion = nil
        let moveError = downloadMoveError
        let rejected = rejectionErrors.removeValue(forKey: taskId)
        redirectCounts.removeValue(forKey: taskId)
        lock.unlock()

        if let rejected = rejected {
            finish(.failure(rejected))
            return
        }
        if let error = error {
            finish(.failure(.networkError(error.localizedDescription)))
            return
        }
        guard let http = task.response as? HTTPURLResponse else {
            finish(.failure(.networkError("No HTTP response received for \(label)")))
            return
        }
        if !(200...299).contains(http.statusCode) {
            let urlStr = http.url?.absoluteString ?? task.originalRequest?.url?.absoluteString ?? ""
            finish(.failure(.httpError(statusCode: http.statusCode, detail: HTTPURLResponse.localizedString(forStatusCode: http.statusCode), url: urlStr)))
            return
        }
        if let moveError = moveError {
            finish(.failure(moveError))
            return
        }
        finish(.success(http))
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

// MARK: - GitHub API Wire Payloads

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

// MARK: - Native AppUpdater

struct AppUpdaterEnvironment: Sendable {
    let repo: String
    let apiBase: String
    let downloadBase: String?
    let humaGithubToken: String?
    let githubToken: String?

    static func fromProcessEnvironment(_ env: [String: String] = ProcessInfo.processInfo.environment) -> AppUpdaterEnvironment {
        let repo = env["HUMA_REPO"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        let apiBase = env["HUMA_RELEASES_API_URL"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        let downloadBase = env["HUMA_RELEASES_DOWNLOAD_BASE"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        let humaToken = env["HUMA_GITHUB_TOKEN"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        let ghToken = env["GITHUB_TOKEN"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        return AppUpdaterEnvironment(
            repo: (repo?.isEmpty == false) ? repo! : AppUpdater.defaultRepo,
            apiBase: (apiBase?.isEmpty == false) ? apiBase! : AppUpdater.defaultApiBase,
            downloadBase: (downloadBase?.isEmpty == false) ? downloadBase : nil,
            humaGithubToken: (humaToken?.isEmpty == false) ? humaToken : nil,
            githubToken: (ghToken?.isEmpty == false) ? ghToken : nil
        )
    }
}

final class AppUpdater: Sendable {
    static let defaultRepo = "langchou/huma"
    static let defaultApiBase = "https://api.github.com"
    static let checksumManifestAssetName = "checksums-macos-app.txt"
    static let maxRedirects = 5
    static let backgroundCheckIntervalSeconds: TimeInterval = 6 * 3600
    static let launchCheckDelaySeconds: TimeInterval = 5.0
    static let maxChecksumsFileBytes = 1024 * 1024

    static var targetZipAssetName: String {
        #if arch(arm64)
        return "Huma-darwin-arm64.zip"
        #else
        return "Huma-darwin-x64.zip"
        #endif
    }

    // Strict positional-argument swap helper: ZERO path interpolation inside script code.
    // $1 = currentPid, $2 = targetAppPath, $3 = stagedAppPath, $4 = stagingRootDir, [$5 = "--no-relaunch"]
    static let swapHelperScript: String = """
    set -u
    trap '' HUP
    PID="$1"
    TARGET="${2%/}"
    STAGED="${3%/}"
    STAGING_ROOT="${4%/}"
    NO_RELAUNCH="${5:-}"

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
        rm -rf -- "$STAGING_ROOT" 2>/dev/null || true
        exit 1
      fi
    fi

    if [ ! -d "$TARGET" ] || [ -L "$TARGET" ]; then
      rm -rf -- "$STAGING_ROOT" 2>/dev/null || true
      exit 1
    fi

    BACKUP="${TARGET}.backup.$$"
    rm -rf -- "$BACKUP" 2>/dev/null || true
    if [ -e "$BACKUP" ] || [ -L "$BACKUP" ]; then
      rm -rf -- "$STAGING_ROOT" 2>/dev/null || true
      if [ "$NO_RELAUNCH" != "--no-relaunch" ]; then
        /usr/bin/open -a "$TARGET" >/dev/null 2>&1 || true
      fi
      exit 1
    fi

    SWAP_OK=0
    if mv -- "$TARGET" "$BACKUP"; then
      if mv -- "$STAGED" "$TARGET"; then
        SWAP_OK=1
      else
        rm -rf -- "$TARGET" 2>/dev/null || true
        mv -- "$BACKUP" "$TARGET" 2>/dev/null || true
      fi
    fi

    if [ "$SWAP_OK" -eq 1 ]; then
      rm -rf -- "$BACKUP" 2>/dev/null || true
    fi
    rm -rf -- "$STAGING_ROOT" 2>/dev/null || true

    if [ "$NO_RELAUNCH" != "--no-relaunch" ]; then
      /usr/bin/open -a "$TARGET" >/dev/null 2>&1 || true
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

    // MARK: - Validation Helpers

    private static let loopbackHosts: Set<String> = ["127.0.0.1", "localhost", "::1", "[::1]"]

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

        // Strategy 1: Explicit HTML comment blocks (`<!-- lang:en --> ... <!-- /lang:en -->` / `<!-- lang:zh-CN --> ...`)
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

    static func isUpdateCacheStale(_ cache: UpdateCheckModel?, now: Date = Date(), interval: TimeInterval = backgroundCheckIntervalSeconds) -> Bool {
        guard let checkedAt = cache?.checkedAt, !checkedAt.isEmpty else {
            return true
        }
        let formatterWithFrac = ISO8601DateFormatter()
        formatterWithFrac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let formatterBasic = ISO8601DateFormatter()
        formatterBasic.formatOptions = [.withInternetDateTime]

        guard let date = formatterWithFrac.date(from: checkedAt) ?? formatterBasic.date(from: checkedAt) else {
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
        data.append(0x0A) // trailing newline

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

    // MARK: - Bundle Location & Staged App Validation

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

    // MARK: - Private Staging Directory

    static func createPrivateStagingDirectory() throws -> String {
        let baseTmp = FileManager.default.temporaryDirectory.path
        let dirName = "huma-app-update-\(ProcessInfo.processInfo.processIdentifier)-\(UUID().uuidString)"
        let path = (baseTmp as NSString).appendingPathComponent(dirName)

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
            // Only send explicitly scoped HUMA_GITHUB_TOKEN to loopback test servers, never ambient GITHUB_TOKEN
            return updaterEnv.humaGithubToken
        }
        return nil
    }

    private func makeEphemeralSession(
        delegate: SafeUpdaterURLSessionDelegate,
        requestTimeout: TimeInterval,
        resourceTimeout: TimeInterval
    ) -> URLSession {
        // Ephemeral configuration inherits macOS System Proxy, PAC, SOCKS5, TLS & IPv6 Happy Eyeballs
        // while keeping zero persistent cache/cookie state on disk.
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

    private func downloadFileSync(
        url: URL,
        to destinationPath: String,
        label: String,
        headers: [String: String],
        timeout: TimeInterval,
        onProgress: @escaping @Sendable (Double?) -> Void
    ) throws {
        let initialUrl = try Self.validateUpdaterUrl(url.absoluteString, label: label)
        let delegate = SafeUpdaterURLSessionDelegate(label: label, maxRedirects: Self.maxRedirects)
        let sem = DispatchSemaphore(value: 0)
        let resultBox = ResultBox<Result<HTTPURLResponse, AppUpdateError>>()

        delegate.configureDownload(
            destinationPath: destinationPath,
            onProgress: onProgress
        ) { outcome in
            resultBox.set(outcome)
            sem.signal()
        }

        let session = makeEphemeralSession(
            delegate: delegate,
            requestTimeout: 30.0,
            resourceTimeout: timeout
        )
        defer { session.finishTasksAndInvalidate() }

        var request = URLRequest(
            url: initialUrl,
            cachePolicy: .reloadIgnoringLocalCacheData,
            timeoutInterval: 30.0
        )
        request.httpMethod = "GET"
        for (key, value) in headers {
            request.setValue(value, forHTTPHeaderField: key)
        }

        let task = session.downloadTask(with: request)
        task.resume()
        sem.wait()

        guard let outcome = resultBox.get() else {
            throw AppUpdateError.networkError("No download result received for \(label)")
        }
        let http = try outcome.get()
        if let finalUrl = http.url {
            _ = try Self.validateUpdaterUrl(finalUrl.absoluteString, label: "redirected \(label)")
            if initialUrl.scheme?.lowercased() == "https" && finalUrl.scheme?.lowercased() != "https" {
                throw AppUpdateError.protocolDowngrade(from: initialUrl.absoluteString, to: finalUrl.absoluteString)
            }
        }

        var st = stat()
        guard lstat(destinationPath, &st) == 0,
              (st.st_mode & S_IFMT) == S_IFREG,
              st.st_size > 0 else {
            throw AppUpdateError.emptyDownload(label)
        }
    }

    // MARK: - Release Discovery & Check

    private static let urlPathSegmentAllowed: CharacterSet =
        CharacterSet.urlPathAllowed.subtracting(CharacterSet(charactersIn: "/"))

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
            if let dlBase = normalizedDownloadBase {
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

    // MARK: - Fail-Closed Download, Verification & Staging

    func stageAndVerifyUpdate(
        release: AppUpdateReleaseInfo,
        targetBundleURL: URL,
        targetAssetName: String = AppUpdater.targetZipAssetName,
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
        guard let checksumAsset = release.assets.first(where: { $0.name == Self.checksumManifestAssetName }) else {
            throw AppUpdateError.missingChecksumFile(Self.checksumManifestAssetName)
        }

        let zipUrl = try Self.validateUpdaterUrl(zipAsset.browserDownloadUrl, label: targetAssetName)
        let checksumUrl = try Self.validateUpdaterUrl(checksumAsset.browserDownloadUrl, label: Self.checksumManifestAssetName)

        // 1. Download & parse checksums-macos-app.txt (fail closed if missing or lacks target entry)
        let baseHeaders = ["User-Agent": "Huma.app/\(config.currentVersion)"]
        let (checksumData, checksumHttp) = try fetchDataSync(
            url: checksumUrl,
            label: Self.checksumManifestAssetName,
            headers: baseHeaders,
            timeout: 30.0,
            maxBytes: Self.maxChecksumsFileBytes
        )
        if !(200...299).contains(checksumHttp.statusCode) {
            throw AppUpdateError.httpError(
                statusCode: checksumHttp.statusCode,
                detail: HTTPURLResponse.localizedString(forStatusCode: checksumHttp.statusCode),
                url: checksumUrl.absoluteString
            )
        }
        guard let checksumText = String(data: checksumData, encoding: .utf8),
              !checksumText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw AppUpdateError.missingChecksumFile(Self.checksumManifestAssetName)
        }
        let checksums = Self.parseChecksumsFile(checksumText)
        guard let expectedSha256 = checksums[targetAssetName] else {
            throw AppUpdateError.missingChecksumEntry(assetName: targetAssetName)
        }

        // 2. Prepare private 0700 staging directory
        let stagingRoot = try Self.createPrivateStagingDirectory()
        var handoffToCaller = false
        defer {
            if !handoffToCaller {
                try? FileManager.default.removeItem(atPath: stagingRoot)
            }
        }

        let zipPath = (stagingRoot as NSString).appendingPathComponent(targetAssetName)
        let extractDir = (stagingRoot as NSString).appendingPathComponent("extracted")
        try FileManager.default.createDirectory(atPath: extractDir, withIntermediateDirectories: true)

        // 3. Stream-download zip with live byte progress
        onProgress(.downloading(version: release.version, progress: 0.0))
        try downloadFileSync(
            url: zipUrl,
            to: zipPath,
            label: targetAssetName,
            headers: baseHeaders,
            timeout: 300.0
        ) { fraction in
            onProgress(.downloading(version: release.version, progress: fraction))
        }

        // 4. Streaming SHA-256 verification via CryptoKit.SHA256
        onProgress(.verifying(version: release.version))
        let actualSha256 = try Self.computeStreamingSha256(fileURL: URL(fileURLWithPath: zipPath))
        guard actualSha256 == expectedSha256 else {
            throw AppUpdateError.checksumMismatch(expected: expectedSha256, actual: actualSha256)
        }

        // 5. Extract via /usr/bin/ditto -xk
        onProgress(.installing(version: release.version))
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

        let stagedAppPath = (extractDir as NSString).appendingPathComponent("Huma.app")

        // 6. Strict staged bundle & signature validation
        try Self.validateStagedAppBundle(
            at: stagedAppPath,
            expectedVersion: release.version,
            expectedBundleIdentifier: AppConfig.bundleIdentifier,
            verifyCodesign: true
        )

        // 7. Best-effort strip quarantine extended attribute
        if FileManager.default.isExecutableFile(atPath: "/usr/bin/xattr") {
            _ = runProcessSync(
                executablePath: "/usr/bin/xattr",
                arguments: ["-dr", "com.apple.quarantine", stagedAppPath],
                environment: ProcessInfo.processInfo.environment
            )
        }

        handoffToCaller = true
        return StagedAppUpdate(
            release: release,
            targetAppPath: targetAppPath,
            stagedAppPath: stagedAppPath,
            stagingRootPath: stagingRoot,
            assetName: targetAssetName,
            sha256: actualSha256
        )
    }

    // MARK: - CLI Sync, Daemon Handoff & Atomic Swap Helper

    func syncInstalledCliBestEffort(stagedAppPath: String, localCliPath: String? = nil) -> Bool {
        let targetCli = localCliPath ?? config.localCliPath
        var st = stat()
        // Only update if ~/.local/bin/huma already exists (respects users who chose not to install CLI)
        guard lstat(targetCli, &st) == 0 else {
            return false
        }

        // Defense-in-depth: ensure every directory component inside staged bundle is a real directory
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
        // Stop daemon cleanly WITHOUT modifying daemonUserStoppedDefaultsKey so the relaunched
        // updated Huma.app automatically starts the new daemon immediately.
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
            // Best-effort handoff; do not block app update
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
        ]
        if !relaunch {
            argStrings.append("--no-relaunch")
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
        return childPid
    }
}
