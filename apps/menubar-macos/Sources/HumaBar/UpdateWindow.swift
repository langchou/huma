import AppKit
import Foundation

// MARK: - Formatting Helpers (Pure & Testable)

func formatByteCount(_ bytes: Int64) -> String {
    guard bytes > 0 else { return "0 MB" }
    let mb = Double(bytes) / (1024.0 * 1024.0)
    if mb >= 0.1 {
        return String(format: "%.1f MB", mb)
    }
    let kb = Double(bytes) / 1024.0
    if kb >= 1.0 {
        return String(format: "%.0f KB", kb)
    }
    return "\(bytes) B"
}

func formatTransferSpeed(_ bytesPerSecond: Double) -> String {
    guard bytesPerSecond > 0 else { return "" }
    let mbps = bytesPerSecond / (1024.0 * 1024.0)
    if mbps >= 0.1 {
        return String(format: "%.1f MB/s", mbps)
    }
    let kbps = bytesPerSecond / 1024.0
    if kbps >= 1.0 {
        return String(format: "%.0f KB/s", kbps)
    }
    return String(format: "%.0f B/s", bytesPerSecond)
}

func formatDownloadStatsLine(_ snapshot: DownloadProgressSnapshot) -> String {
    var parts: [String] = []
    if let pct = snapshot.percent {
        parts.append("\(min(100, max(0, pct)))%")
    }
    if let total = snapshot.totalBytes, total > 0 {
        parts.append("\(formatByteCount(snapshot.bytesDownloaded)) / \(formatByteCount(total))")
    } else if snapshot.bytesDownloaded > 0 {
        parts.append(formatByteCount(snapshot.bytesDownloaded))
    }
    let speed = formatTransferSpeed(snapshot.bytesPerSecond)
    if !speed.isEmpty {
        parts.append(speed)
    }
    return parts.joined(separator: " · ")
}

func formatMarkdownReleaseNotes(_ rawNotes: String, fallback: String) -> NSAttributedString {
    // Strip HTML comment markers and raw HTML tags safely (zero HTML rendering/injection)
    var cleaned = rawNotes
        .replacingOccurrences(of: "\r\n", with: "\n")
        .replacingOccurrences(of: "\r", with: "\n")
    if let htmlCommentRe = try? NSRegularExpression(pattern: #"<!--[\s\S]*?-->"#) {
        cleaned = htmlCommentRe.stringByReplacingMatches(
            in: cleaned,
            range: NSRange(cleaned.startIndex..., in: cleaned),
            withTemplate: ""
        )
    }
    if let htmlTagRe = try? NSRegularExpression(pattern: #"</?[A-Za-z][^>]*>"#) {
        cleaned = htmlTagRe.stringByReplacingMatches(
            in: cleaned,
            range: NSRange(cleaned.startIndex..., in: cleaned),
            withTemplate: ""
        )
    }
    let trimmedAll = cleaned.trimmingCharacters(in: .whitespacesAndNewlines)
    let text = trimmedAll.isEmpty ? fallback : trimmedAll

    let result = NSMutableAttributedString()
    let baseFont = NSFont.systemFont(ofSize: 12.5)
    let boldFont = NSFont.boldSystemFont(ofSize: 12.5)
    let headingFont = NSFont.boldSystemFont(ofSize: 13.5)
    let codeFont = NSFont.monospacedSystemFont(ofSize: 11.5, weight: .regular)
    let textColor = NSColor.labelColor
    let secondaryColor = NSColor.secondaryLabelColor
    let codeBgColor = NSColor.quaternaryLabelColor.withAlphaComponent(0.25)

    func appendInline(_ line: String, font: NSFont, color: NSColor, paragraphStyle: NSParagraphStyle) {
        let pattern = #"(\*\*[^*]+\*\*|__[^_]+__|`[^`]+`|\[[^\]]+\]\([^)]+\))"#
        guard let regex = try? NSRegularExpression(pattern: pattern) else {
            result.append(NSAttributedString(string: line, attributes: [
                .font: font,
                .foregroundColor: color,
                .paragraphStyle: paragraphStyle,
            ]))
            return
        }
        let fullRange = NSRange(line.startIndex..., in: line)
        let matches = regex.matches(in: line, range: fullRange)
        var cursor = line.startIndex

        for match in matches {
            guard let matchRange = Range(match.range, in: line) else { continue }
            if cursor < matchRange.lowerBound {
                result.append(NSAttributedString(string: String(line[cursor..<matchRange.lowerBound]), attributes: [
                    .font: font,
                    .foregroundColor: color,
                    .paragraphStyle: paragraphStyle,
                ]))
            }
            let token = String(line[matchRange])
            if (token.hasPrefix("**") && token.hasSuffix("**") && token.count > 4)
                || (token.hasPrefix("__") && token.hasSuffix("__") && token.count > 4) {
                let inner = String(token.dropFirst(2).dropLast(2))
                result.append(NSAttributedString(string: inner, attributes: [
                    .font: boldFont,
                    .foregroundColor: color,
                    .paragraphStyle: paragraphStyle,
                ]))
            } else if token.hasPrefix("`") && token.hasSuffix("`") && token.count > 2 {
                let inner = String(token.dropFirst(1).dropLast(1))
                result.append(NSAttributedString(string: " \(inner) ", attributes: [
                    .font: codeFont,
                    .foregroundColor: color,
                    .backgroundColor: codeBgColor,
                    .paragraphStyle: paragraphStyle,
                ]))
            } else if token.hasPrefix("["),
                      let closeBracket = token.firstIndex(of: "]") {
                let label = String(token[token.index(after: token.startIndex)..<closeBracket])
                result.append(NSAttributedString(string: label, attributes: [
                    .font: font,
                    .foregroundColor: NSColor.linkColor,
                    .paragraphStyle: paragraphStyle,
                ]))
            } else {
                result.append(NSAttributedString(string: token, attributes: [
                    .font: font,
                    .foregroundColor: color,
                    .paragraphStyle: paragraphStyle,
                ]))
            }
            cursor = matchRange.upperBound
        }
        if cursor < line.endIndex {
            result.append(NSAttributedString(string: String(line[cursor...]), attributes: [
                .font: font,
                .foregroundColor: color,
                .paragraphStyle: paragraphStyle,
            ]))
        }
    }

    let lines = text.components(separatedBy: "\n")
    var inCodeFence = false
    for (idx, rawLine) in lines.enumerated() {
        let trimmed = rawLine.trimmingCharacters(in: .whitespaces)
        if trimmed.hasPrefix("```") {
            inCodeFence.toggle()
            continue
        }
        if trimmed.isEmpty {
            if result.length > 0 && idx < lines.count - 1 {
                result.append(NSAttributedString(string: "\n"))
            }
            continue
        }
        if !inCodeFence && trimmed.count >= 3 {
            let chars = Set(trimmed)
            if chars.count == 1, let only = chars.first, (only == "-" || only == "*" || only == "_") {
                continue
            }
        }

        let para = NSMutableParagraphStyle()
        para.lineSpacing = 3.0
        para.paragraphSpacing = 5.0

        if inCodeFence {
            para.headIndent = 10.0
            para.firstLineHeadIndent = 10.0
            result.append(NSAttributedString(string: rawLine, attributes: [
                .font: codeFont,
                .foregroundColor: textColor,
                .backgroundColor: codeBgColor,
                .paragraphStyle: para,
            ]))
        } else if trimmed.hasPrefix("### ") || trimmed.hasPrefix("## ") || trimmed.hasPrefix("# ") {
            let heading = trimmed.drop(while: { $0 == "#" || $0 == " " })
            para.paragraphSpacingBefore = (result.length > 0) ? 8.0 : 0.0
            appendInline(String(heading), font: headingFont, color: textColor, paragraphStyle: para)
        } else if trimmed.hasPrefix("- ") || trimmed.hasPrefix("* ") || trimmed.hasPrefix("• ") {
            para.headIndent = 14.0
            para.firstLineHeadIndent = 2.0
            let body = String(trimmed.dropFirst(2))
            result.append(NSAttributedString(string: "• ", attributes: [
                .font: baseFont,
                .foregroundColor: secondaryColor,
                .paragraphStyle: para,
            ]))
            appendInline(body, font: baseFont, color: textColor, paragraphStyle: para)
        } else {
            appendInline(trimmed, font: baseFont, color: textColor, paragraphStyle: para)
        }

        if idx + 1 < lines.count {
            result.append(NSAttributedString(string: "\n"))
        }
    }

    return result
}

// MARK: - Update Window State & Actions

enum UpdateWindowState: Sendable, Equatable {
    case checking
    case upToDate(currentVersion: String, checkedAt: String?)
    case available(
        currentVersion: String,
        version: String,
        tagName: String,
        assetSizeBytes: Int64?,
        releaseUrl: String?,
        localizedNotes: String
    )
    case downloading(DownloadProgressSnapshot, releaseUrl: String?)
    case reconnecting(DownloadProgressSnapshot, releaseUrl: String?)
    case verifying(version: String, releaseUrl: String?)
    case unpacking(version: String, releaseUrl: String?)
    case readyToRestart(
        staged: StagedAppUpdate,
        currentVersion: String,
        localizedNotes: String,
        daemonSyncing: Bool
    )
    case stuck(reason: InPlaceRejectionReason, detail: String, releaseUrl: String?)
    case error(message: String, releaseUrl: String?)

    var isLiveProgressState: Bool {
        switch self {
        case .downloading, .reconnecting, .verifying, .unpacking:
            return true
        default:
            return false
        }
    }
}

@MainActor
struct UpdateWindowActions {
    let onCheckAgain: () -> Void
    let onDownloadAndInstall: () -> Void
    let onRemindInThreeDays: () -> Void
    let onSkipVersion: (String) -> Void
    let onCancelDownload: () -> Void
    let onRestartToUpdate: () -> Void
    let onInstallOnQuit: () -> Void
    let onOpenReleasePage: (String?) -> Void
    let onOpenApplications: () -> Void
    let onRetry: () -> Void
    let onPreferencesChanged: (UpdatePreferences) -> Void
}

// MARK: - Native AppKit UpdateWindowController

@MainActor
final class UpdateWindowController: NSWindowController, NSWindowDelegate, NSTextFieldDelegate {
    private var currentState: UpdateWindowState
    private var l10n: L10n
    private var preferences: UpdatePreferences
    private let currentVersion: String
    private let actions: UpdateWindowActions

    // Persistent top/bottom chrome
    private let headerVersionLabel = NSTextField(labelWithString: "")
    private let headerStatusIcon = NSImageView()
    private let bodyContainer = NSView()

    // Live progress subviews (updated in-place without layout flicker)
    private var progressIndicator: NSProgressIndicator?
    private var progressHeadlineLabel: NSTextField?
    private var progressStatsLabel: NSTextField?
    private var progressSubLabel: NSTextField?
    private var renderedBodyKind: String = ""
    private var activeReleaseUrl: String?
    private var activeAvailableVersion: String?

    // Inline Preferences footer controls
    private let prefsTitleLabel = NSTextField(labelWithString: "")
    private let autoCheckCheckbox = NSButton(checkboxWithTitle: "", target: nil, action: nil)
    private let intervalPopup = NSPopUpButton(frame: .zero, pullsDown: false)
    private let autoDownloadCheckbox = NSButton(checkboxWithTitle: "", target: nil, action: nil)
    private let mirrorLabel = NSTextField(labelWithString: "")
    private let mirrorField = NSTextField()
    private let mirrorApplyButton = NSButton(title: "", target: nil, action: nil)
    private let mirrorErrorLabel = NSTextField(labelWithString: "")

    init(
        currentVersion: String,
        l10n: L10n,
        preferences: UpdatePreferences,
        initialState: UpdateWindowState,
        actions: UpdateWindowActions
    ) {
        self.currentVersion = normalizeSemver(currentVersion)
        self.l10n = l10n
        self.preferences = preferences
        self.currentState = initialState
        self.actions = actions

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 492, height: 520),
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        window.title = l10n.updateWindowTitle
        window.isReleasedWhenClosed = false
        window.backgroundColor = .windowBackgroundColor
        window.center()

        super.init(window: window)
        window.delegate = self
        buildLayout()
        syncPreferencesUI()
        renderState(initialState)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func showAndFocus() {
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
    }

    func update(state: UpdateWindowState, l10n: L10n, preferences: UpdatePreferences) {
        let localeChanged = (self.l10n.locale != l10n.locale)
        let stateChanged = (self.currentState != state)
        self.l10n = l10n
        if self.preferences != preferences || localeChanged {
            self.preferences = preferences
            syncPreferencesUI()
        }
        if !stateChanged && !localeChanged {
            return
        }
        self.currentState = state
        window?.title = l10n.updateWindowTitle
        if localeChanged {
            renderedBodyKind = ""
        }
        renderState(state)
    }

    // MARK: - Window Chrome Layout

    private func buildLayout() {
        guard let contentView = window?.contentView else { return }

        let rootStack = NSStackView()
        rootStack.orientation = .vertical
        rootStack.alignment = .leading
        rootStack.spacing = 14
        rootStack.translatesAutoresizingMaskIntoConstraints = false
        contentView.addSubview(rootStack)

        NSLayoutConstraint.activate([
            rootStack.topAnchor.constraint(equalTo: contentView.topAnchor, constant: 20),
            rootStack.leadingAnchor.constraint(equalTo: contentView.leadingAnchor, constant: 20),
            rootStack.trailingAnchor.constraint(equalTo: contentView.trailingAnchor, constant: -20),
            rootStack.bottomAnchor.constraint(equalTo: contentView.bottomAnchor, constant: -18),
        ])

        // 1. Header Bar (App Icon + Title + Current Version + Trailing Status Icon)
        let headerRow = NSView()
        headerRow.translatesAutoresizingMaskIntoConstraints = false

        let iconView = NSImageView()
        iconView.translatesAutoresizingMaskIntoConstraints = false
        iconView.imageScaling = .scaleProportionallyUpOrDown
        if let appIcon = NSApp.applicationIconImage {
            iconView.image = appIcon
        } else if let fallback = NSImage(systemSymbolName: "arrow.triangle.2.circlepath.circle.fill", accessibilityDescription: "Huma") {
            iconView.image = fallback
        }

        let titleLabel = NSTextField(labelWithString: "Huma")
        titleLabel.font = NSFont.systemFont(ofSize: 17, weight: .semibold)
        titleLabel.textColor = .labelColor
        titleLabel.translatesAutoresizingMaskIntoConstraints = false

        headerVersionLabel.stringValue = "v\(currentVersion)"
        headerVersionLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .regular)
        headerVersionLabel.textColor = .secondaryLabelColor
        headerVersionLabel.translatesAutoresizingMaskIntoConstraints = false

        headerStatusIcon.translatesAutoresizingMaskIntoConstraints = false
        headerStatusIcon.imageScaling = .scaleProportionallyUpOrDown

        headerRow.addSubview(iconView)
        headerRow.addSubview(titleLabel)
        headerRow.addSubview(headerVersionLabel)
        headerRow.addSubview(headerStatusIcon)

        NSLayoutConstraint.activate([
            headerRow.heightAnchor.constraint(equalToConstant: 46),
            iconView.leadingAnchor.constraint(equalTo: headerRow.leadingAnchor),
            iconView.centerYAnchor.constraint(equalTo: headerRow.centerYAnchor),
            iconView.widthAnchor.constraint(equalToConstant: 44),
            iconView.heightAnchor.constraint(equalToConstant: 44),

            titleLabel.leadingAnchor.constraint(equalTo: iconView.trailingAnchor, constant: 12),
            titleLabel.topAnchor.constraint(equalTo: iconView.topAnchor, constant: 2),

            headerVersionLabel.leadingAnchor.constraint(equalTo: titleLabel.leadingAnchor),
            headerVersionLabel.topAnchor.constraint(equalTo: titleLabel.bottomAnchor, constant: 2),

            headerStatusIcon.trailingAnchor.constraint(equalTo: headerRow.trailingAnchor),
            headerStatusIcon.centerYAnchor.constraint(equalTo: headerRow.centerYAnchor),
            headerStatusIcon.widthAnchor.constraint(equalToConstant: 24),
            headerStatusIcon.heightAnchor.constraint(equalToConstant: 24),
        ])

        rootStack.addArrangedSubview(headerRow)
        headerRow.widthAnchor.constraint(equalTo: rootStack.widthAnchor).isActive = true

        // 2. Dynamic State Body
        bodyContainer.translatesAutoresizingMaskIntoConstraints = false
        rootStack.addArrangedSubview(bodyContainer)
        bodyContainer.widthAnchor.constraint(equalTo: rootStack.widthAnchor).isActive = true
        bodyContainer.heightAnchor.constraint(greaterThanOrEqualToConstant: 270).isActive = true

        // 3. Divider + Inline Update Preferences Footer
        let sep = NSBox()
        sep.boxType = .separator
        sep.translatesAutoresizingMaskIntoConstraints = false
        rootStack.addArrangedSubview(sep)
        sep.widthAnchor.constraint(equalTo: rootStack.widthAnchor).isActive = true

        let prefsBox = buildPreferencesSection()
        rootStack.addArrangedSubview(prefsBox)
        prefsBox.widthAnchor.constraint(equalTo: rootStack.widthAnchor).isActive = true
    }

    private func buildPreferencesSection() -> NSView {
        let container = NSStackView()
        container.orientation = .vertical
        container.alignment = .leading
        container.spacing = 8
        container.translatesAutoresizingMaskIntoConstraints = false

        prefsTitleLabel.font = NSFont.systemFont(ofSize: 11.5, weight: .semibold)
        prefsTitleLabel.textColor = .secondaryLabelColor
        container.addArrangedSubview(prefsTitleLabel)

        // Row 1: Auto-check + Interval selector (1h / 6h / 24h)
        let row1 = NSStackView()
        row1.orientation = .horizontal
        row1.alignment = .centerY
        row1.spacing = 10
        row1.translatesAutoresizingMaskIntoConstraints = false

        autoCheckCheckbox.target = self
        autoCheckCheckbox.action = #selector(handleAutoCheckToggled)
        autoCheckCheckbox.font = NSFont.systemFont(ofSize: 12)

        intervalPopup.target = self
        intervalPopup.action = #selector(handleIntervalChanged)
        intervalPopup.controlSize = .small
        intervalPopup.font = NSFont.systemFont(ofSize: 12)

        let spacer1 = NSView()
        spacer1.setContentHuggingPriority(.defaultLow, for: .horizontal)
        row1.addArrangedSubview(autoCheckCheckbox)
        row1.addArrangedSubview(spacer1)
        row1.addArrangedSubview(intervalPopup)
        container.addArrangedSubview(row1)
        row1.widthAnchor.constraint(equalTo: container.widthAnchor).isActive = true

        // Row 2: Auto-download in background
        autoDownloadCheckbox.target = self
        autoDownloadCheckbox.action = #selector(handleAutoDownloadToggled)
        autoDownloadCheckbox.font = NSFont.systemFont(ofSize: 12)
        container.addArrangedSubview(autoDownloadCheckbox)

        // Row 3: Optional Download Mirror (HTTPS-only)
        let row3 = NSStackView()
        row3.orientation = .horizontal
        row3.alignment = .centerY
        row3.spacing = 8
        row3.translatesAutoresizingMaskIntoConstraints = false

        mirrorLabel.font = NSFont.systemFont(ofSize: 12)
        mirrorLabel.textColor = .labelColor
        mirrorLabel.setContentHuggingPriority(.required, for: .horizontal)

        mirrorField.controlSize = .small
        mirrorField.font = NSFont.systemFont(ofSize: 12)
        mirrorField.delegate = self
        mirrorField.target = self
        mirrorField.action = #selector(handleApplyMirror)
        mirrorField.setContentHuggingPriority(.defaultLow, for: .horizontal)

        mirrorApplyButton.bezelStyle = .rounded
        mirrorApplyButton.controlSize = .small
        mirrorApplyButton.target = self
        mirrorApplyButton.action = #selector(handleApplyMirror)

        row3.addArrangedSubview(mirrorLabel)
        row3.addArrangedSubview(mirrorField)
        row3.addArrangedSubview(mirrorApplyButton)
        container.addArrangedSubview(row3)
        row3.widthAnchor.constraint(equalTo: container.widthAnchor).isActive = true

        mirrorErrorLabel.font = NSFont.systemFont(ofSize: 11)
        mirrorErrorLabel.textColor = .systemRed
        mirrorErrorLabel.isHidden = true
        container.addArrangedSubview(mirrorErrorLabel)

        return container
    }

    private func syncPreferencesUI() {
        prefsTitleLabel.stringValue = l10n.prefsHeader
        autoCheckCheckbox.title = l10n.prefsAutoCheck
        autoCheckCheckbox.state = preferences.autoCheck ? .on : .off

        intervalPopup.removeAllItems()
        let intervalTitles = [
            l10n.prefsIntervalOption(hours: 1),
            l10n.prefsIntervalOption(hours: 6),
            l10n.prefsIntervalOption(hours: 24),
        ]
        intervalPopup.addItems(withTitles: intervalTitles)
        let selectedIdx = UpdatePreferences.validIntervals.firstIndex(of: preferences.checkIntervalHours) ?? 1
        intervalPopup.selectItem(at: selectedIdx)
        intervalPopup.isEnabled = preferences.autoCheck

        autoDownloadCheckbox.title = l10n.prefsAutoDownload
        autoDownloadCheckbox.state = preferences.autoDownload ? .on : .off
        autoDownloadCheckbox.isEnabled = preferences.autoCheck

        mirrorLabel.stringValue = l10n.prefsMirrorLabel
        mirrorField.placeholderString = l10n.prefsMirrorPlaceholder
        if window?.firstResponder != mirrorField.currentEditor() {
            mirrorField.stringValue = preferences.mirror ?? ""
        }
        mirrorApplyButton.title = l10n.prefsApplyButton
        mirrorErrorLabel.isHidden = true
    }

    // MARK: - Body Rendering Across All States

    private func renderState(_ state: UpdateWindowState) {
        updateHeaderStatusIcon(for: state)

        // Fast-path in-place update for live download/verify/unpack progress (zero layout flicker)
        if state.isLiveProgressState && renderedBodyKind == "progress" {
            updateProgressViewsInPlace(for: state)
            return
        }

        bodyContainer.subviews.forEach { $0.removeFromSuperview() }
        progressIndicator = nil
        progressHeadlineLabel = nil
        progressStatsLabel = nil
        progressSubLabel = nil
        activeReleaseUrl = nil
        activeAvailableVersion = nil

        let view: NSView
        switch state {
        case .checking:
            renderedBodyKind = "checking"
            view = buildCheckingBody()
        case .upToDate(let currentVer, let checkedAt):
            renderedBodyKind = "upToDate"
            view = buildUpToDateBody(currentVersion: currentVer, checkedAt: checkedAt)
        case .available(let currentVer, let latestVer, _, let assetSize, let releaseUrl, let notes):
            renderedBodyKind = "available"
            activeReleaseUrl = releaseUrl
            activeAvailableVersion = latestVer
            view = buildAvailableBody(
                currentVersion: currentVer,
                latestVersion: latestVer,
                assetSizeBytes: assetSize,
                notes: notes
            )
        case .downloading(_, let releaseUrl),
             .reconnecting(_, let releaseUrl),
             .verifying(_, let releaseUrl),
             .unpacking(_, let releaseUrl):
            renderedBodyKind = "progress"
            activeReleaseUrl = releaseUrl
            view = buildProgressBody()
            updateProgressViewsInPlace(for: state)
        case .readyToRestart(let staged, let currentVer, let notes, let daemonSyncing):
            renderedBodyKind = "readyToRestart"
            activeReleaseUrl = staged.release.htmlUrl
            view = buildReadyToRestartBody(
                staged: staged,
                currentVersion: currentVer,
                notes: notes,
                daemonSyncing: daemonSyncing
            )
        case .stuck(_, let detail, let releaseUrl):
            renderedBodyKind = "stuck"
            activeReleaseUrl = releaseUrl
            view = buildStuckBody(detail: detail)
        case .error(let message, let releaseUrl):
            renderedBodyKind = "error"
            activeReleaseUrl = releaseUrl
            view = buildErrorBody(message: message)
        }

        view.translatesAutoresizingMaskIntoConstraints = false
        bodyContainer.addSubview(view)
        NSLayoutConstraint.activate([
            view.topAnchor.constraint(equalTo: bodyContainer.topAnchor),
            view.leadingAnchor.constraint(equalTo: bodyContainer.leadingAnchor),
            view.trailingAnchor.constraint(equalTo: bodyContainer.trailingAnchor),
            view.bottomAnchor.constraint(equalTo: bodyContainer.bottomAnchor),
        ])
    }

    private func updateHeaderStatusIcon(for state: UpdateWindowState) {
        let spec: (symbol: String, color: NSColor)
        switch state {
        case .checking:
            spec = ("arrow.triangle.2.circlepath.circle", .secondaryLabelColor)
        case .upToDate:
            spec = ("checkmark.circle.fill", .systemGreen)
        case .available:
            spec = ("arrow.down.circle.fill", .controlAccentColor)
        case .downloading, .verifying, .unpacking:
            spec = ("arrow.down.circle", .controlAccentColor)
        case .reconnecting:
            spec = ("wifi.exclamationmark", .systemOrange)
        case .readyToRestart:
            spec = ("checkmark.seal.fill", .systemGreen)
        case .stuck:
            spec = ("exclamationmark.triangle.fill", .systemOrange)
        case .error:
            spec = ("exclamationmark.circle.fill", .systemRed)
        }
        if let img = NSImage(systemSymbolName: spec.symbol, accessibilityDescription: nil) {
            let cfg = NSImage.SymbolConfiguration(pointSize: 20, weight: .medium)
            headerStatusIcon.image = img.withSymbolConfiguration(cfg)
            headerStatusIcon.contentTintColor = spec.color
        }
    }

    private func makeReleaseNotesScrollView(notes: String) -> NSScrollView {
        let scrollView = NSScrollView()
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = false
        scrollView.autohidesScrollers = true
        scrollView.borderType = .bezelBorder
        scrollView.drawsBackground = true
        scrollView.backgroundColor = .textBackgroundColor
        scrollView.translatesAutoresizingMaskIntoConstraints = false

        let textView = NSTextView(frame: NSRect(x: 0, y: 0, width: 440, height: 170))
        textView.minSize = NSSize(width: 0, height: 150)
        textView.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
        textView.isVerticallyResizable = true
        textView.isHorizontallyResizable = false
        textView.autoresizingMask = [.width]
        textView.textContainer?.containerSize = NSSize(width: 440, height: CGFloat.greatestFiniteMagnitude)
        textView.textContainer?.widthTracksTextView = true
        textView.isEditable = false
        textView.isSelectable = true
        textView.drawsBackground = true
        textView.backgroundColor = .textBackgroundColor
        textView.textContainerInset = NSSize(width: 10, height: 10)
        textView.textStorage?.setAttributedString(
            formatMarkdownReleaseNotes(notes, fallback: l10n.noReleaseNotes)
        )

        scrollView.documentView = textView
        scrollView.heightAnchor.constraint(greaterThanOrEqualToConstant: 155).isActive = true
        return scrollView
    }

    private func makeButton(
        title: String,
        action: Selector,
        isPrimary: Bool = false
    ) -> NSButton {
        let btn = NSButton(title: title, target: self, action: action)
        btn.bezelStyle = .rounded
        if isPrimary {
            btn.keyEquivalent = "\r"
        }
        return btn
    }

    private func buildCheckingBody() -> NSView {
        let stack = NSStackView()
        stack.orientation = .vertical
        stack.alignment = .centerX
        stack.spacing = 12

        let topSpacer = NSView()
        let spinner = NSProgressIndicator()
        spinner.style = .spinning
        spinner.controlSize = .regular
        spinner.startAnimation(nil)

        let label = NSTextField(labelWithString: l10n.windowCheckingTitle)
        label.font = NSFont.systemFont(ofSize: 14, weight: .medium)
        label.textColor = .labelColor

        let bottomSpacer = NSView()
        stack.addArrangedSubview(topSpacer)
        stack.addArrangedSubview(spinner)
        stack.addArrangedSubview(label)
        stack.addArrangedSubview(bottomSpacer)
        topSpacer.heightAnchor.constraint(equalTo: bottomSpacer.heightAnchor).isActive = true
        return stack
    }

    private func buildUpToDateBody(currentVersion: String, checkedAt: String?) -> NSView {
        let stack = NSStackView()
        stack.orientation = .vertical
        stack.alignment = .centerX
        stack.spacing = 10

        let topSpacer = NSView()
        let icon = NSImageView()
        icon.translatesAutoresizingMaskIntoConstraints = false
        if let img = NSImage(systemSymbolName: "checkmark.circle.fill", accessibilityDescription: nil) {
            icon.image = img.withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 34, weight: .regular))
            icon.contentTintColor = .systemGreen
        }
        icon.widthAnchor.constraint(equalToConstant: 40).isActive = true
        icon.heightAnchor.constraint(equalToConstant: 40).isActive = true

        let title = NSTextField(labelWithString: l10n.windowUpToDateTitle)
        title.font = NSFont.systemFont(ofSize: 15, weight: .semibold)
        title.textColor = .labelColor

        let verDetail = NSTextField(labelWithString: "Huma v\(normalizeSemver(currentVersion))")
        verDetail.font = NSFont.monospacedDigitSystemFont(ofSize: 12.5, weight: .regular)
        verDetail.textColor = .secondaryLabelColor

        let rel = l10n.relativeTime(checkedAt) ?? (l10n.isZh ? "刚刚" : "just now")
        let checkedLabel = NSTextField(labelWithString: l10n.windowLastChecked(rel))
        checkedLabel.font = NSFont.systemFont(ofSize: 11.5)
        checkedLabel.textColor = .tertiaryLabelColor

        let checkAgainBtn = makeButton(title: l10n.windowCheckAgainButton, action: #selector(handleCheckAgainClick), isPrimary: true)

        let bottomSpacer = NSView()
        stack.addArrangedSubview(topSpacer)
        stack.addArrangedSubview(icon)
        stack.addArrangedSubview(title)
        stack.addArrangedSubview(verDetail)
        stack.addArrangedSubview(checkedLabel)
        stack.addArrangedSubview(checkAgainBtn)
        stack.addArrangedSubview(bottomSpacer)
        topSpacer.heightAnchor.constraint(equalTo: bottomSpacer.heightAnchor).isActive = true
        return stack
    }

    private func buildAvailableBody(
        currentVersion: String,
        latestVersion: String,
        assetSizeBytes: Int64?,
        notes: String
    ) -> NSView {
        let stack = NSStackView()
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 10

        // Top badge row: version delta + asset size
        let badgeRow = NSStackView()
        badgeRow.orientation = .horizontal
        badgeRow.alignment = .centerY
        badgeRow.spacing = 8

        let deltaPill = NSView()
        deltaPill.wantsLayer = true
        deltaPill.layer?.backgroundColor = NSColor.controlAccentColor.withAlphaComponent(0.14).cgColor
        deltaPill.layer?.cornerRadius = 6
        deltaPill.translatesAutoresizingMaskIntoConstraints = false

        let deltaLabel = NSTextField(labelWithString: "v\(normalizeSemver(currentVersion)) → v\(normalizeSemver(latestVersion))")
        deltaLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12.5, weight: .semibold)
        deltaLabel.textColor = .controlAccentColor
        deltaLabel.translatesAutoresizingMaskIntoConstraints = false
        deltaPill.addSubview(deltaLabel)
        NSLayoutConstraint.activate([
            deltaLabel.topAnchor.constraint(equalTo: deltaPill.topAnchor, constant: 4),
            deltaLabel.bottomAnchor.constraint(equalTo: deltaPill.bottomAnchor, constant: -4),
            deltaLabel.leadingAnchor.constraint(equalTo: deltaPill.leadingAnchor, constant: 8),
            deltaLabel.trailingAnchor.constraint(equalTo: deltaPill.trailingAnchor, constant: -8),
        ])
        badgeRow.addArrangedSubview(deltaPill)

        if let size = assetSizeBytes, size > 0 {
            let sizeLabel = NSTextField(labelWithString: formatByteCount(size))
            sizeLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .regular)
            sizeLabel.textColor = .secondaryLabelColor
            badgeRow.addArrangedSubview(sizeLabel)
        }

        let spacer = NSView()
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)
        badgeRow.addArrangedSubview(spacer)

        let releasePageBtn = makeButton(title: l10n.releaseNotesButton, action: #selector(handleOpenReleasePageClick))
        releasePageBtn.controlSize = .small
        badgeRow.addArrangedSubview(releasePageBtn)

        stack.addArrangedSubview(badgeRow)
        badgeRow.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true

        // Scrollable Markdown release notes
        let notesScroll = makeReleaseNotesScrollView(notes: notes)
        stack.addArrangedSubview(notesScroll)
        notesScroll.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true

        // Action buttons row
        let btnRow = NSStackView()
        btnRow.orientation = .horizontal
        btnRow.alignment = .centerY
        btnRow.spacing = 8

        let skipBtn = makeButton(title: l10n.windowSkipVersionButton, action: #selector(handleSkipVersionClick))
        let snoozeBtn = makeButton(title: l10n.windowRemindIn3DaysButton, action: #selector(handleSnoozeClick))
        let btnSpacer = NSView()
        btnSpacer.setContentHuggingPriority(.defaultLow, for: .horizontal)
        let installBtn = makeButton(title: l10n.windowDownloadAndInstallButton, action: #selector(handleDownloadClick), isPrimary: true)

        btnRow.addArrangedSubview(skipBtn)
        btnRow.addArrangedSubview(snoozeBtn)
        btnRow.addArrangedSubview(btnSpacer)
        btnRow.addArrangedSubview(installBtn)
        stack.addArrangedSubview(btnRow)
        btnRow.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true

        return stack
    }

    private func buildProgressBody() -> NSView {
        let stack = NSStackView()
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12

        let topSpacer = NSView()
        topSpacer.heightAnchor.constraint(equalToConstant: 24).isActive = true

        let headline = NSTextField(labelWithString: "")
        headline.font = NSFont.systemFont(ofSize: 14.5, weight: .semibold)
        headline.textColor = .labelColor
        progressHeadlineLabel = headline

        let bar = NSProgressIndicator()
        bar.style = .bar
        bar.minValue = 0
        bar.maxValue = 100
        bar.isIndeterminate = false
        bar.controlSize = .regular
        bar.translatesAutoresizingMaskIntoConstraints = false
        progressIndicator = bar

        let stats = NSTextField(labelWithString: "")
        stats.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        stats.textColor = .secondaryLabelColor
        progressStatsLabel = stats

        let sub = NSTextField(labelWithString: "")
        sub.font = NSFont.systemFont(ofSize: 12)
        sub.textColor = .tertiaryLabelColor
        progressSubLabel = sub

        let midSpacer = NSView()
        midSpacer.setContentHuggingPriority(.defaultLow, for: .vertical)

        let btnRow = NSStackView()
        btnRow.orientation = .horizontal
        btnRow.alignment = .centerY
        btnRow.spacing = 8

        let escapeBtn = makeButton(title: l10n.windowOpenBrowserEscapeButton, action: #selector(handleOpenReleasePageClick))
        let btnSpacer = NSView()
        btnSpacer.setContentHuggingPriority(.defaultLow, for: .horizontal)
        let cancelBtn = makeButton(title: l10n.cancelButton, action: #selector(handleCancelDownloadClick))

        btnRow.addArrangedSubview(escapeBtn)
        btnRow.addArrangedSubview(btnSpacer)
        btnRow.addArrangedSubview(cancelBtn)

        stack.addArrangedSubview(topSpacer)
        stack.addArrangedSubview(headline)
        stack.addArrangedSubview(bar)
        stack.addArrangedSubview(stats)
        stack.addArrangedSubview(sub)
        stack.addArrangedSubview(midSpacer)
        stack.addArrangedSubview(btnRow)

        bar.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
        btnRow.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
        return stack
    }

    private func updateProgressViewsInPlace(for state: UpdateWindowState) {
        guard let bar = progressIndicator,
              let headline = progressHeadlineLabel,
              let stats = progressStatsLabel,
              let sub = progressSubLabel else {
            return
        }
        switch state {
        case .downloading(let snap, let releaseUrl):
            activeReleaseUrl = releaseUrl
            headline.stringValue = l10n.downloadingUpdate(snap.version, percent: snap.percent)
            if let frac = snap.fractionCompleted {
                bar.isIndeterminate = false
                bar.doubleValue = frac * 100.0
            } else {
                bar.isIndeterminate = true
                bar.startAnimation(nil)
            }
            stats.stringValue = formatDownloadStatsLine(snap)
            sub.stringValue = l10n.windowPhaseDownloadingSub
        case .reconnecting(let snap, let releaseUrl):
            activeReleaseUrl = releaseUrl
            headline.stringValue = l10n.reconnectingUpdate(attempt: snap.attempt, maxAttempts: snap.maxAttempts)
            if let frac = snap.fractionCompleted {
                bar.isIndeterminate = false
                bar.doubleValue = frac * 100.0
            } else {
                bar.isIndeterminate = true
                bar.startAnimation(nil)
            }
            stats.stringValue = formatDownloadStatsLine(snap)
            sub.stringValue = l10n.windowPhaseReconnectingSub
        case .verifying(let ver, let releaseUrl):
            activeReleaseUrl = releaseUrl
            headline.stringValue = l10n.verifyingSha256
            bar.isIndeterminate = true
            bar.startAnimation(nil)
            stats.stringValue = "v\(normalizeSemver(ver))"
            sub.stringValue = l10n.windowPhaseVerifyingSub
        case .unpacking(let ver, let releaseUrl):
            activeReleaseUrl = releaseUrl
            headline.stringValue = l10n.unpackingUpdate
            bar.isIndeterminate = true
            bar.startAnimation(nil)
            stats.stringValue = "v\(normalizeSemver(ver))"
            sub.stringValue = l10n.windowPhaseUnpackingSub
        default:
            break
        }
    }

    private func buildReadyToRestartBody(
        staged: StagedAppUpdate,
        currentVersion: String,
        notes: String,
        daemonSyncing: Bool
    ) -> NSView {
        let stack = NSStackView()
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 10

        let titleRow = NSStackView()
        titleRow.orientation = .horizontal
        titleRow.alignment = .centerY
        titleRow.spacing = 8

        let checkIcon = NSImageView()
        if let img = NSImage(systemSymbolName: "checkmark.circle.fill", accessibilityDescription: nil) {
            checkIcon.image = img.withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 16, weight: .semibold))
            checkIcon.contentTintColor = .systemGreen
        }
        let titleLabel = NSTextField(labelWithString: l10n.windowReadyToRestartTitle(staged.release.version))
        titleLabel.font = NSFont.systemFont(ofSize: 14, weight: .semibold)
        titleLabel.textColor = .labelColor

        let deltaLabel = NSTextField(labelWithString: "v\(normalizeSemver(currentVersion)) → v\(normalizeSemver(staged.release.version))")
        deltaLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .medium)
        deltaLabel.textColor = .secondaryLabelColor

        titleRow.addArrangedSubview(checkIcon)
        titleRow.addArrangedSubview(titleLabel)
        titleRow.addArrangedSubview(deltaLabel)
        stack.addArrangedSubview(titleRow)

        let notesScroll = makeReleaseNotesScrollView(notes: notes)
        stack.addArrangedSubview(notesScroll)
        notesScroll.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true

        if daemonSyncing {
            let noticeBox = NSView()
            noticeBox.wantsLayer = true
            noticeBox.layer?.backgroundColor = NSColor.systemOrange.withAlphaComponent(0.14).cgColor
            noticeBox.layer?.cornerRadius = 6
            noticeBox.translatesAutoresizingMaskIntoConstraints = false

            let warnIcon = NSImageView()
            warnIcon.translatesAutoresizingMaskIntoConstraints = false
            if let img = NSImage(systemSymbolName: "exclamationmark.triangle.fill", accessibilityDescription: nil) {
                warnIcon.image = img.withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 13, weight: .medium))
                warnIcon.contentTintColor = .systemOrange
            }

            let noticeText = NSTextField(wrappingLabelWithString: l10n.windowDaemonBusyNotice)
            noticeText.font = NSFont.systemFont(ofSize: 11.5)
            noticeText.textColor = .labelColor
            noticeText.translatesAutoresizingMaskIntoConstraints = false

            noticeBox.addSubview(warnIcon)
            noticeBox.addSubview(noticeText)
            NSLayoutConstraint.activate([
                warnIcon.leadingAnchor.constraint(equalTo: noticeBox.leadingAnchor, constant: 10),
                warnIcon.centerYAnchor.constraint(equalTo: noticeBox.centerYAnchor),
                warnIcon.widthAnchor.constraint(equalToConstant: 16),
                warnIcon.heightAnchor.constraint(equalToConstant: 16),

                noticeText.leadingAnchor.constraint(equalTo: warnIcon.trailingAnchor, constant: 8),
                noticeText.trailingAnchor.constraint(equalTo: noticeBox.trailingAnchor, constant: -10),
                noticeText.topAnchor.constraint(equalTo: noticeBox.topAnchor, constant: 7),
                noticeText.bottomAnchor.constraint(equalTo: noticeBox.bottomAnchor, constant: -7),
            ])
            stack.addArrangedSubview(noticeBox)
            noticeBox.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
        }

        let btnRow = NSStackView()
        btnRow.orientation = .horizontal
        btnRow.alignment = .centerY
        btnRow.spacing = 8

        let laterBtn = makeButton(title: l10n.windowLaterInstallOnQuitButton, action: #selector(handleInstallOnQuitClick))
        let spacer = NSView()
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)
        let restartBtn = makeButton(title: l10n.windowRestartToUpdateButton, action: #selector(handleRestartToUpdateClick), isPrimary: true)

        btnRow.addArrangedSubview(laterBtn)
        btnRow.addArrangedSubview(spacer)
        btnRow.addArrangedSubview(restartBtn)
        stack.addArrangedSubview(btnRow)
        btnRow.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true

        return stack
    }

    private func buildStuckBody(detail: String) -> NSView {
        let stack = NSStackView()
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12

        let topSpacer = NSView()
        topSpacer.heightAnchor.constraint(equalToConstant: 12).isActive = true

        let title = NSTextField(labelWithString: l10n.cannotUpdateInPlaceTitle)
        title.font = NSFont.systemFont(ofSize: 15, weight: .semibold)
        title.textColor = .labelColor

        let msg = NSTextField(wrappingLabelWithString: detail)
        msg.font = NSFont.systemFont(ofSize: 12.5)
        msg.textColor = .secondaryLabelColor
        msg.preferredMaxLayoutWidth = 448

        let midSpacer = NSView()
        midSpacer.setContentHuggingPriority(.defaultLow, for: .vertical)

        let btnRow = NSStackView()
        btnRow.orientation = .horizontal
        btnRow.alignment = .centerY
        btnRow.spacing = 8

        let openReleasesBtn = makeButton(title: l10n.openReleasesButton, action: #selector(handleOpenReleasePageClick))
        let spacer = NSView()
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)
        let openAppsBtn = makeButton(title: l10n.windowOpenApplicationsButton, action: #selector(handleOpenApplicationsClick), isPrimary: true)

        btnRow.addArrangedSubview(openReleasesBtn)
        btnRow.addArrangedSubview(spacer)
        btnRow.addArrangedSubview(openAppsBtn)

        stack.addArrangedSubview(topSpacer)
        stack.addArrangedSubview(title)
        stack.addArrangedSubview(msg)
        stack.addArrangedSubview(midSpacer)
        stack.addArrangedSubview(btnRow)
        btnRow.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
        return stack
    }

    private func buildErrorBody(message: String) -> NSView {
        let stack = NSStackView()
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12

        let topSpacer = NSView()
        topSpacer.heightAnchor.constraint(equalToConstant: 12).isActive = true

        let title = NSTextField(labelWithString: l10n.updateInstallFailedTitle)
        title.font = NSFont.systemFont(ofSize: 15, weight: .semibold)
        title.textColor = .labelColor

        let detailBox = NSView()
        detailBox.wantsLayer = true
        detailBox.layer?.backgroundColor = NSColor.systemRed.withAlphaComponent(0.10).cgColor
        detailBox.layer?.cornerRadius = 6
        detailBox.translatesAutoresizingMaskIntoConstraints = false

        let msg = NSTextField(wrappingLabelWithString: message)
        msg.font = NSFont.systemFont(ofSize: 12.5)
        msg.textColor = .labelColor
        msg.isSelectable = true
        msg.preferredMaxLayoutWidth = 428
        msg.translatesAutoresizingMaskIntoConstraints = false
        detailBox.addSubview(msg)
        NSLayoutConstraint.activate([
            msg.topAnchor.constraint(equalTo: detailBox.topAnchor, constant: 10),
            msg.bottomAnchor.constraint(equalTo: detailBox.bottomAnchor, constant: -10),
            msg.leadingAnchor.constraint(equalTo: detailBox.leadingAnchor, constant: 12),
            msg.trailingAnchor.constraint(equalTo: detailBox.trailingAnchor, constant: -12),
        ])

        let midSpacer = NSView()
        midSpacer.setContentHuggingPriority(.defaultLow, for: .vertical)

        let btnRow = NSStackView()
        btnRow.orientation = .horizontal
        btnRow.alignment = .centerY
        btnRow.spacing = 8

        let openReleasesBtn = makeButton(title: l10n.openReleasesButton, action: #selector(handleOpenReleasePageClick))
        let spacer = NSView()
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)
        let retryBtn = makeButton(title: l10n.retryButton, action: #selector(handleRetryClick), isPrimary: true)

        btnRow.addArrangedSubview(openReleasesBtn)
        btnRow.addArrangedSubview(spacer)
        btnRow.addArrangedSubview(retryBtn)

        stack.addArrangedSubview(topSpacer)
        stack.addArrangedSubview(title)
        stack.addArrangedSubview(detailBox)
        stack.addArrangedSubview(midSpacer)
        stack.addArrangedSubview(btnRow)
        detailBox.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
        btnRow.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
        return stack
    }

    // MARK: - Button & Preference Handlers

    @objc private func handleCheckAgainClick() {
        actions.onCheckAgain()
    }

    @objc private func handleDownloadClick() {
        actions.onDownloadAndInstall()
    }

    @objc private func handleSnoozeClick() {
        actions.onRemindInThreeDays()
        window?.close()
    }

    @objc private func handleSkipVersionClick() {
        if let ver = activeAvailableVersion {
            actions.onSkipVersion(ver)
        }
        window?.close()
    }

    @objc private func handleCancelDownloadClick() {
        actions.onCancelDownload()
    }

    @objc private func handleRestartToUpdateClick() {
        actions.onRestartToUpdate()
    }

    @objc private func handleInstallOnQuitClick() {
        actions.onInstallOnQuit()
        window?.close()
    }

    @objc private func handleOpenReleasePageClick() {
        actions.onOpenReleasePage(activeReleaseUrl)
    }

    @objc private func handleOpenApplicationsClick() {
        actions.onOpenApplications()
    }

    @objc private func handleRetryClick() {
        actions.onRetry()
    }

    @objc private func handleAutoCheckToggled() {
        preferences.autoCheck = (autoCheckCheckbox.state == .on)
        intervalPopup.isEnabled = preferences.autoCheck
        autoDownloadCheckbox.isEnabled = preferences.autoCheck
        actions.onPreferencesChanged(preferences)
    }

    @objc private func handleIntervalChanged() {
        let idx = intervalPopup.indexOfSelectedItem
        if idx >= 0 && idx < UpdatePreferences.validIntervals.count {
            preferences.checkIntervalHours = UpdatePreferences.validIntervals[idx]
            actions.onPreferencesChanged(preferences)
        }
    }

    @objc private func handleAutoDownloadToggled() {
        preferences.autoDownload = (autoDownloadCheckbox.state == .on)
        actions.onPreferencesChanged(preferences)
    }

    @objc private func handleApplyMirror() {
        let raw = mirrorField.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        if raw.isEmpty {
            mirrorErrorLabel.isHidden = true
            preferences.mirror = nil
            actions.onPreferencesChanged(preferences)
            return
        }
        guard let validated = AppUpdater.validateMirrorUrl(raw) else {
            mirrorErrorLabel.stringValue = l10n.prefsMirrorInvalidError
            mirrorErrorLabel.isHidden = false
            return
        }
        mirrorErrorLabel.isHidden = true
        mirrorField.stringValue = validated
        preferences.mirror = validated
        actions.onPreferencesChanged(preferences)
    }
}
