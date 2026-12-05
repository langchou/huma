import type {
  AppBootstrap,
  AutostartStatus,
  ConfiguredRemote,
  DaemonStatusReport,
  DesktopUpdateState,
  DetectedHarnessInfo,
  DlpAuditEvent,
  GitCommitDetail,
  GitLogEntry,
  GitRefsResult,
  HumaConfig,
  ListSessionsResult,
  Locale,
  PermissionsStatusReport,
  RecentReleaseEntry,
  RemoteQuotaReport,
  SessionDetail,
  SessionHeadSummary,
  StatusReport,
  ToolAvailability,
  V1MigrationStatus,
} from "./types.ts";

const now = Date.now();
const minsAgo = (m: number) => new Date(now - m * 60_000).toISOString();
const hoursAgo = (h: number) => new Date(now - h * 3_600_000).toISOString();

function localDayHour(daysOffset: number, hour: number, minute = 15): string {
  const base = new Date(now);
  const target = new Date(
    base.getFullYear(),
    base.getMonth(),
    base.getDate() + daysOffset,
    hour,
    minute,
    0,
    0,
  );
  // Never emit a future timestamp for today
  if (daysOffset === 0 && target.getTime() > now - 60_000) {
    return new Date(now - Math.max(2, minute) * 60_000).toISOString();
  }
  return target.toISOString();
}

const DEMO_RECENT_RELEASES: RecentReleaseEntry[] = [
  {
    version: "0.3.3",
    tag: "v0.3.3",
    date: "2026-12-02",
    notesByLocale: {
      "zh-CN": `### 新功能
- 新增按 Agent 分组的会话浏览器，并支持在单条会话内查看全部跨端 3-way 合并轨迹与 \`merges.json\` 详情。
- 提交历史新增多泳道 SVG DAG 提交图，支持 \`device/*\` 分支一键无损合并到 \`main\`。
### 改进与优化
- \`latest.json\` 静态发布清单内嵌近 25 个版本双语变更记录，点击更新无需额外请求 GitHub API 即可聚合展示版本跨度。`,
      en: `### Features
- Added agent-grouped Sessions browser with per-session 3-way merge timeline and \`merges.json\` inspection.
- Added multi-lane SVG DAG Commit History with 1-click lossless merge of \`device/*\` branches into \`main\`.
### Improvements
- Embedded recent bilingual changelog entries in static \`latest.json\` so multi-version updates aggregate without GitHub API rate limits.`,
    },
  },
  {
    version: "0.3.2",
    tag: "v0.3.2",
    date: "2026-12-01",
    notesByLocale: {
      "zh-CN": `### 新功能
- 支持在「语义变更 (Huma IR)」与「原始 Git Diff」双视图间一键切换，直达新增对话轮次。
### 改进与优化
- 更新下载引入 30s 空闲卡顿看门狗与 HTTP \`Range\` 断点续传，弱网与代理切换下自动恢复。
### 问题修复
- 修复 \`HumaConfigSchema\` 在执行 CLI 写配置时误清除共享 \`config.update\` 偏好的问题。`,
      en: `### Features
- Added dual Diff switcher between Semantic Huma IR (turns/artifacts) and Raw Git Unified Diff.
### Improvements
- Added 30s idle stall watchdog and HTTP \`Range\` resume for reliable downloads behind flaky networks or proxies.
### Bug Fixes
- Preserved shared \`config.update\` preferences inside \`HumaConfigSchema\` on CLI config writes.`,
    },
  },
  {
    version: "0.3.1",
    tag: "v0.3.1",
    date: "2026-11-30",
    notesByLocale: {
      "zh-CN": `### 新功能
- 上游挂载支持可视化配置 7 类存储目的地（Cloudflare R2、S3、WebDAV、Git、本地目录、rclone），凭据直接原子写入 \`0600\` 的 \`credentials.json\`。
### 改进与优化
- Apple Silicon 下 Rosetta 运行的 \`x64\` 包自动识别并自愈升级至原生 \`arm64\` 版本。
### 安全增强
- 第三方加速镜像返回异常 \`206 Content-Range\` 或 SHA-256 校验不匹配时强制 fail-closed 并自动回退官方 GitHub。`,
      en: `### Features
- Visual mount wizard for all 7 remote destinations (Cloudflare R2, S3, WebDAV, Git, Local Folder, rclone) writing secrets atomically to \`0600\` \`credentials.json\`.
### Improvements
- Auto-heal Rosetta \`x64\` installs on Apple Silicon directly to native \`arm64\` builds.
### Security
- Enforced fail-closed SHA-256 verification and automatic canonical GitHub failover when mirrors return corrupted \`206 Content-Range\` responses.`,
    },
  },
  {
    version: "0.3.0",
    tag: "v0.3.0",
    date: "2026-11-29",
    notesByLocale: {
      "zh-CN": `### 新功能
- 全新跨平台 Tauri v2 桌面端，支持 macOS / Windows / Linux 系统托盘常驻与关闭最小化到托盘。
### 问题修复
- 修复旧版 LaunchAgent 退出时可能误杀后台替换子进程的隐患，改用独立会话 \`setsid\` + fd-3 握手。`,
      en: `### Features
- Cross-platform Tauri v2 desktop app with native system tray and minimize-to-tray across macOS, Windows, and Linux.
### Bug Fixes
- Hardened atomic swap helper with detached \`setsid\` session + fd-3 readiness handshake for legacy LaunchAgents.`,
    },
  },
];

export interface DemoStore {
  bootstrap: AppBootstrap;
  config: HumaConfig;
  status: StatusReport;
  harnesses: DetectedHarnessInfo[];
  daemon: DaemonStatusReport;
  daemonLogs: string[];
  autostart: AutostartStatus;
  permissions: PermissionsStatusReport;
  sessionsData: ListSessionsResult;
  sessionDetails: Record<string, SessionDetail>;
  dlpAuditEvents: DlpAuditEvent[];
  migrationStatus: V1MigrationStatus;
  gitRefs: GitRefsResult;
  commits: GitLogEntry[];
  commitDetails: Record<string, GitCommitDetail>;
  remotes: ConfiguredRemote[];
  remoteQuotas: Record<string, RemoteQuotaReport>;
  localCoalescePending: {
    snapshotsRemoved: number;
    identicalSnapshotsRemoved: number;
    outboxEventsPruned: number;
    orphanPacksRemoved: number;
    orphanChunksRemoved: number;
    bytesReclaimed: number;
  };
  tools: ToolAvailability;
  updateState: DesktopUpdateState;
  skillInstalled: boolean;
  demoRemotePullApplied: boolean;
}

export function createDemoStore(): DemoStore {
  const urlLang =
    typeof window !== "undefined" && typeof window.location?.search === "string"
      ? new URLSearchParams(window.location.search).get("lang")
      : null;
  const defaultLocale: Locale =
    urlLang === "en" || urlLang === "zh-CN"
      ? urlLang
      : typeof navigator !== "undefined" &&
          typeof navigator.language === "string" &&
          navigator.language.toLowerCase().startsWith("en")
        ? "en"
        : "zh-CN";
  const forceOnboarding =
    typeof window !== "undefined" &&
    typeof window.location?.search === "string" &&
    new URLSearchParams(window.location.search).get("onboarding") === "1";
  const forceMigratePrompt =
    typeof window !== "undefined" &&
    typeof window.location?.search === "string" &&
    new URLSearchParams(window.location.search).get("migrate") === "1";
  const forceDemoPull =
    typeof window !== "undefined" &&
    typeof window.location?.search === "string" &&
    new URLSearchParams(window.location.search).get("demoPull") === "1";
  const forceDemoUpload =
    !forceDemoPull &&
    typeof window !== "undefined" &&
    typeof window.location?.search === "string" &&
    new URLSearchParams(window.location.search).get("demoUpload") === "1";
  const forceDemoLocal =
    typeof window !== "undefined" &&
    typeof window.location?.search === "string" &&
    new URLSearchParams(window.location.search).get("demoLocal") === "1";

  const harnesses: DetectedHarnessInfo[] = [
    {
      harness: "antigravity",
      displayName: "Antigravity",
      detected: true,
      enabled: true,
      dataDir: "~/.gemini/antigravity",
      autoMirror: false,
      supportsCrossAgentMirror: false,
      mirroredSessionsCount: 0,
    },
    {
      harness: "claude-code",
      displayName: "Claude Code",
      detected: true,
      enabled: true,
      dataDir: "~/.claude/projects",
      autoMirror: false,
      supportsCrossAgentMirror: true,
      mirroredSessionsCount: 0,
    },
    {
      harness: "codex",
      displayName: "Codex",
      detected: true,
      enabled: true,
      dataDir: "~/.codex/sessions",
      autoMirror: false,
      supportsCrossAgentMirror: true,
      mirroredSessionsCount: 0,
    },
    {
      harness: "pi",
      displayName: "Pi",
      detected: true,
      enabled: true,
      dataDir: "~/.pi/agent/sessions",
      autoMirror: false,
      supportsCrossAgentMirror: true,
      mirroredSessionsCount: 0,
    },
    {
      harness: "agy-cli",
      displayName: "Antigravity CLI",
      detected: true,
      enabled: true,
      dataDir: "~/.gemini/antigravity-cli",
      autoMirror: false,
      supportsCrossAgentMirror: false,
      mirroredSessionsCount: 0,
    },
    {
      harness: "kimi",
      displayName: "Kimi Code",
      detected: true,
      enabled: true,
      dataDir: "~/.kimi-code/sessions",
      autoMirror: false,
      supportsCrossAgentMirror: true,
      mirroredSessionsCount: 0,
    },
    {
      harness: "opencode",
      displayName: "OpenCode",
      detected: true,
      enabled: true,
      dataDir: "~/.local/share/opencode",
      autoMirror: false,
      supportsCrossAgentMirror: true,
      mirroredSessionsCount: 0,
    },
    {
      harness: "zcode",
      displayName: "ZCode",
      detected: true,
      enabled: true,
      dataDir: "~/.zcode/cli/db",
      autoMirror: false,
      supportsCrossAgentMirror: true,
      mirroredSessionsCount: 0,
    },
    {
      harness: "claude-desktop",
      displayName: "Claude Desktop",
      detected: true,
      enabled: true,
      dataDir: "~/Library/Application Support/Claude",
      autoMirror: false,
      supportsCrossAgentMirror: false,
      mirroredSessionsCount: 0,
    },
    {
      harness: "workbuddy",
      displayName: "WorkBuddy",
      detected: true,
      enabled: true,
      dataDir: "~/.workbuddy/projects",
      autoMirror: false,
      supportsCrossAgentMirror: true,
      mirroredSessionsCount: 0,
    },
    {
      harness: "cursor",
      displayName: "Cursor",
      detected: true,
      enabled: false,
      dataDir: "~/.cursor/chats",
      autoMirror: false,
      supportsCrossAgentMirror: true,
      mirroredSessionsCount: 0,
    },
  ];

  const remotes: ConfiguredRemote[] = [
    {
      name: "origin",
      url: "r2://huma-storage/main",
      kind: "s3",
      providerHint: "r2",
      endpoint: "https://8a4f...e1c2.r2.cloudflarestorage.com",
      accountId: "8a4f9d0e1c2b3a4f5e6d7c8b9a0f1e2d",
      hydrationMode: "on-demand",
      encTier: "e2ee-passphrase",
      quota: {
        preset: "r2-free",
        maxBytes: 9_500_000_000,
        warnPercent: 80,
        onExceed: "rotate",
        rotate: {
          compactBundles: true,
          keepRecentBundles: 2,
          pruneOrphanBlobs: true,
          evictOldestBlobs: false,
          targetPercent: 80,
        },
      },
      hasStoredCredentials: true,
      hasEncryptionPassphrase: true,
      isDefault: true,
      updatedAt: minsAgo(2),
    },
    {
      name: "icloud-backup",
      url: "~/Library/Mobile Documents/com~apple~CloudDocs/HumaRepo",
      kind: "local",
      providerHint: "local-folder",
      hydrationMode: "eager",
      encTier: "e2ee-passphrase",
      hasStoredCredentials: false,
      hasEncryptionPassphrase: true,
      isDefault: false,
      updatedAt: hoursAgo(3),
    },
  ];

  const commits: GitLogEntry[] = [
    {
      sha: "c7ccb69d8e390c8bf532023a748d38a1d6e1be18",
      shortSha: "c7ccb69",
      parents: ["71a2d883f2bc001c7f1941ae9c2b81a0e922014c", "9b4e10a441ef8d99a01b72c184550c0e1123a812"],
      refs: ["HEAD -> main", "origin/main", "tag: checkpoint/v0.2.7"],
      branches: ["main", "origin/main"],
      checkpoints: ["checkpoint/v0.2.7"],
      authorName: "MacBook-Pro",
      authorEmail: "macbook-pro@huma.local",
      authoredAt: minsAgo(18),
      subject: "Auto-merge device/mac-studio: v0.2.7 updater & antigravity-23ff7628",
      body: "Lossless 3-way structural merge preserving turns from both MacBook-Pro and Mac-Studio.",
      trailers: { "Huma-Device": "MacBook-Pro", "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["antigravity-23ff7628"],
      filesCount: 4,
      insertions: 142,
      deletions: 18,
    },
    {
      sha: "9b4e10a441ef8d99a01b72c184550c0e1123a812",
      shortSha: "9b4e10a",
      parents: ["71a2d883f2bc001c7f1941ae9c2b81a0e922014c"],
      refs: ["device/mac-studio", "origin/device/mac-studio"],
      branches: ["device/mac-studio", "origin/device/mac-studio"],
      checkpoints: [],
      authorName: "Mac-Studio",
      authorEmail: "mac-studio@huma.local",
      authoredAt: hoursAgo(2),
      subject: "Snapshot antigravity-23ff7628: CLI scutil proxy & curl fallback",
      body: "",
      trailers: { "Huma-Device": "Mac-Studio", "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["antigravity-23ff7628"],
      filesCount: 3,
      insertions: 86,
      deletions: 7,
    },
    {
      sha: "71a2d883f2bc001c7f1941ae9c2b81a0e922014c",
      shortSha: "71a2d88",
      parents: ["d151fb30c849f2a1d28e882a91a44f003cc1198a", "87af7c54b199a0e4d23c1b2980f7730c1824ef01"],
      refs: [],
      branches: [],
      checkpoints: [],
      authorName: "MacBook-Pro",
      authorEmail: "macbook-pro@huma.local",
      authoredAt: hoursAgo(4),
      subject: "Auto-merge device/work-mbp: R2 6-way parallel upload & triage",
      body: "",
      trailers: { "Huma-Device": "MacBook-Pro", "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["claude-r2-parallel-upload"],
      filesCount: 3,
      insertions: 109,
      deletions: 14,
    },
    {
      sha: "d151fb30c849f2a1d28e882a91a44f003cc1198a",
      shortSha: "d151fb3",
      parents: ["87af7c54b199a0e4d23c1b2980f7730c1824ef01"],
      refs: ["tag: checkpoint/native-sync-ok"],
      branches: [],
      checkpoints: ["checkpoint/native-sync-ok"],
      authorName: "Mac-Studio",
      authorEmail: "mac-studio@huma.local",
      authoredAt: hoursAgo(19),
      subject: "Snapshot codex-protobuf-wire-codec & agy-cli restore verification",
      body: "",
      trailers: { "Huma-Device": "Mac-Studio", "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["codex-protobuf-wire-codec", "agy-cli-jetbox-sync"],
      filesCount: 6,
      insertions: 215,
      deletions: 31,
    },
    {
      sha: "87af7c54b199a0e4d23c1b2980f7730c1824ef01",
      shortSha: "87af7c5",
      parents: ["52ce01a94d1e2b8f77c30e1129aa43bc8910de01"],
      refs: ["device/work-mbp"],
      branches: ["device/work-mbp"],
      checkpoints: [],
      authorName: "Work-MBP",
      authorEmail: "work-mbp@huma.local",
      authoredAt: localDayHour(-1, 21, 10),
      subject: "Initial snapshot: pi-harness-adapter-bidi (6 new adapters)",
      body: "",
      trailers: { "Huma-Device": "Work-MBP", "Huma-Project": "pi-88c1e0" },
      projectsTouched: ["pi-88c1e0"],
      sessionsTouched: ["pi-harness-adapter-bidi"],
      filesCount: 2,
      insertions: 94,
      deletions: 0,
    },
    {
      sha: "52ce01a94d1e2b8f77c30e1129aa43bc8910de01",
      shortSha: "52ce01a",
      parents: ["41bd02f83c0d1a7e66b20d00189932ab7801cd02"],
      refs: [],
      branches: [],
      checkpoints: [],
      authorName: "MacBook-Pro",
      authorEmail: "macbook-pro@huma.local",
      authoredAt: localDayHour(-1, 18, 40),
      subject: "Snapshot antigravity-23ff7628: editorial bento layout pass",
      body: "",
      trailers: { "Huma-Device": "MacBook-Pro", "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["antigravity-23ff7628"],
      filesCount: 3,
      insertions: 68,
      deletions: 11,
    },
    {
      sha: "41bd02f83c0d1a7e66b20d00189932ab7801cd02",
      shortSha: "41bd02f",
      parents: ["30ac03e72b9c096d55a19c990788219a6790bc03"],
      refs: [],
      branches: [],
      checkpoints: [],
      authorName: "MacBook-Pro",
      authorEmail: "macbook-pro@huma.local",
      authoredAt: localDayHour(-1, 14, 25),
      subject: "Snapshot claude-r2-parallel-upload: quota & auto-rotate tests",
      body: "",
      trailers: { "Huma-Device": "MacBook-Pro", "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["claude-r2-parallel-upload"],
      filesCount: 2,
      insertions: 54,
      deletions: 6,
    },
    {
      sha: "30ac03e72b9c096d55a19c990788219a6790bc03",
      shortSha: "30ac03e",
      parents: ["209b04d61a8b985c44908b88967710895689ab04"],
      refs: [],
      branches: [],
      checkpoints: [],
      authorName: "Mac-Studio",
      authorEmail: "mac-studio@huma.local",
      authoredAt: localDayHour(-1, 11, 5),
      subject: "Snapshot codex-protobuf-wire-codec: summary index parser",
      body: "",
      trailers: { "Huma-Device": "Mac-Studio", "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["codex-protobuf-wire-codec"],
      filesCount: 2,
      insertions: 41,
      deletions: 3,
    },
    {
      sha: "209b04d61a8b985c44908b88967710895689ab04",
      shortSha: "209b04d",
      parents: ["108a05c5097a874b33897a778566097845789a05"],
      refs: [],
      branches: [],
      checkpoints: [],
      authorName: "MacBook-Pro",
      authorEmail: "macbook-pro@huma.local",
      authoredAt: localDayHour(-1, 9, 20),
      subject: "Snapshot agy-cli-jetbox-sync: cross-machine resume check",
      body: "",
      trailers: { "Huma-Device": "MacBook-Pro", "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["agy-cli-jetbox-sync"],
      filesCount: 1,
      insertions: 28,
      deletions: 0,
    },
    {
      sha: "108a05c5097a874b33897a778566097845789a05",
      shortSha: "108a05c",
      parents: [],
      refs: [],
      branches: [],
      checkpoints: [],
      authorName: "MacBook-Pro",
      authorEmail: "macbook-pro@huma.local",
      authoredAt: localDayHour(-2, 16, 10),
      subject: "Snapshot antigravity-23ff7628: Tauri v2 tray & IPC scaffolding",
      body: "",
      trailers: { "Huma-Device": "MacBook-Pro", "Huma-Project": "huma-4f91a2" },
      projectsTouched: ["huma-4f91a2"],
      sessionsTouched: ["antigravity-23ff7628"],
      filesCount: 4,
      insertions: 120,
      deletions: 0,
    },
  ];

  const agySessionId = "0195a8f0-1122-7c00-8001-000000000001";
  const claudeSessionId = "0195a8f0-1122-7c00-8002-000000000002";

  const agyHeads: SessionHeadSummary[] = [
    {
      headId: "head-pc1-antigravity",
      sessionId: agySessionId,
      ownerDeviceId: "MacBook-Pro",
      harness: "antigravity",
      sourceConversationId: "23ff7628-176c-4118-bae2-57091f45ce76",
      headSnapshotHash: "snap-agy-c7ccb69",
      tipTurnHash: "turn-068-a91f02",
      status: "active",
      turnCount: 44,
      artifactCount: 3,
      hasNativeMirror: true,
      nativeMirrorHydrated: true,
      nativeMirrorRedacted: false,
      lastTurnAt: minsAgo(2),
      updatedAt: minsAgo(2),
    },
    {
      headId: "head-pc2-claude",
      sessionId: agySessionId,
      ownerDeviceId: "Mac-Studio",
      harness: "claude-code",
      sourceConversationId: "claude-fork-8a91",
      headSnapshotHash: "snap-claude-9b4e10",
      tipTurnHash: "turn-060b-d14e22",
      forkedFromHeadId: "head-pc1-antigravity",
      forkedFromTurnHash: "turn-044-f102c8",
      forkReason: "Cross-agent handoff to Claude Code",
      status: "active",
      turnCount: 16,
      artifactCount: 1,
      hasNativeMirror: true,
      nativeMirrorHydrated: false,
      nativeMirrorRedacted: false,
      lastTurnAt: minsAgo(24),
      updatedAt: minsAgo(24),
    },
    {
      headId: "head-work-codex",
      sessionId: agySessionId,
      ownerDeviceId: "Work-MBP",
      harness: "codex",
      sourceConversationId: "codex-fork-4b11",
      headSnapshotHash: "snap-codex-77ee10",
      tipTurnHash: "turn-052c-10ab44",
      forkedFromHeadId: "head-pc1-antigravity",
      forkedFromTurnHash: "turn-044-f102c8",
      forkReason: "Parallel CI test triage",
      status: "active",
      turnCount: 8,
      artifactCount: 1,
      hasNativeMirror: true,
      nativeMirrorHydrated: false,
      nativeMirrorRedacted: true,
      lastTurnAt: hoursAgo(2),
      updatedAt: hoursAgo(2),
    },
  ];

  const claudeHeads: SessionHeadSummary[] = [
    {
      headId: "head-r2-macbook",
      sessionId: claudeSessionId,
      ownerDeviceId: "MacBook-Pro",
      harness: "claude-code",
      sourceConversationId: "claude-conv-01",
      headSnapshotHash: "snap-r2-71a2d8",
      tipTurnHash: "turn-041-c44d19",
      status: "active",
      turnCount: 29,
      artifactCount: 2,
      hasNativeMirror: true,
      nativeMirrorHydrated: true,
      nativeMirrorRedacted: false,
      lastTurnAt: minsAgo(38),
      updatedAt: minsAgo(38),
    },
    {
      headId: "head-r2-workmbp",
      sessionId: claudeSessionId,
      ownerDeviceId: "Work-MBP",
      harness: "claude-code",
      sourceConversationId: "claude-conv-01-work",
      headSnapshotHash: "snap-r2-87af7c",
      tipTurnHash: "turn-039b-2201aa",
      forkedFromHeadId: "head-r2-macbook",
      forkedFromTurnHash: "turn-028-99aa10",
      forkReason: "Concurrent device continuation",
      status: "active",
      turnCount: 12,
      artifactCount: 1,
      hasNativeMirror: true,
      nativeMirrorHydrated: false,
      nativeMirrorRedacted: false,
      lastTurnAt: hoursAgo(4),
      updatedAt: hoursAgo(4),
    },
  ];

  const dlpAuditEvents: DlpAuditEvent[] = [
    {
      id: "dlp-evt-001",
      sessionId: agySessionId,
      headId: "head-pc1-antigravity",
      targetKind: "turn",
      targetRef: "turn-067-b10c92",
      ruleId: "OPENAI_API_KEY",
      actionTaken: "redacted",
      matchCount: 1,
      createdAt: minsAgo(25),
    },
    {
      id: "dlp-evt-002",
      sessionId: agySessionId,
      headId: "head-work-codex",
      targetKind: "native_mirror",
      targetRef: "conversations/codex-fork-4b11.jsonl",
      ruleId: "AWS_SECRET_ACCESS_KEY",
      actionTaken: "stripped",
      matchCount: 2,
      createdAt: hoursAgo(2),
    },
    {
      id: "dlp-evt-003",
      sessionId: claudeSessionId,
      headId: "head-r2-macbook",
      targetKind: "user_artifact",
      targetRef: "benchmark-r2.json",
      ruleId: "CLOUDFLARE_API_TOKEN",
      actionTaken: "redacted",
      matchCount: 1,
      createdAt: hoursAgo(4),
    },
  ];

  const sessionsData: ListSessionsResult = {
    projects: [
      {
        meta: {
          schemaVersion: 1,
          fingerprint: "huma-4f91a2",
          name: "huma",
          kind: "git",
          gitRootCommit: "87af7c54b199",
          gitRemoteUrl: "git@github.com:langchou/huma.git",
          harnesses: ["antigravity", "claude-code", "codex", "agy-cli"],
          createdAt: hoursAgo(72),
          updatedAt: minsAgo(2),
        },
        sessionCount: 4,
        localPaths: ["/Users/dev/huma"],
      },
      {
        meta: {
          schemaVersion: 1,
          fingerprint: "pi-88c1e0",
          name: "pi",
          kind: "git",
          gitRootCommit: "aa12ff009811",
          gitRemoteUrl: null,
          harnesses: ["pi"],
          createdAt: hoursAgo(48),
          updatedAt: hoursAgo(26),
        },
        sessionCount: 1,
        localPaths: ["/Users/dev/pi"],
      },
      {
        meta: {
          schemaVersion: 1,
          fingerprint: "pzds-19b4d0",
          name: "pzds-sc",
          kind: "directory",
          gitRootCommit: null,
          gitRemoteUrl: null,
          harnesses: ["kimi"],
          createdAt: hoursAgo(2),
          updatedAt: minsAgo(5),
        },
        sessionCount: 0,
        localPaths: ["/Users/dev/pzds-sc"],
      },
    ],
    sessions: [
      {
        projectFingerprint: "huma-4f91a2",
        projectName: "huma",
        meta: {
          schemaVersion: 2,
          id: agySessionId,
          slug: "antigravity-23ff7628",
          title: "Huma v2 纯 Rust 引擎与多 Head 并发同步架构",
          sourceHarness: "antigravity",
          sourceConversationId: "23ff7628-176c-4118-bae2-57091f45ce76",
          sourceDevice: "MacBook-Pro",
          codeCommitSha: "c7ccb69",
          codeBranch: "v2",
          tags: ["desktop", "tauri", "v2", "multi-head"],
          createdAt: hoursAgo(20),
          updatedAt: minsAgo(2),
        },
        turnCount: 68,
        artifactCount: 3,
        mergeCount: 2,
        lastTurnAt: minsAgo(2),
        sessionId: agySessionId,
        originDeviceId: "macbook-pro",
        headCount: agyHeads.length,
        heads: agyHeads,
        dlpRedactionsCount: 2,
        hasUnhydratedMirror: true,
      },
      {
        projectFingerprint: "huma-4f91a2",
        projectName: "huma",
        meta: {
          schemaVersion: 2,
          id: claudeSessionId,
          slug: "claude-r2-parallel-upload",
          title: "Cloudflare R2 并行分片上传与 FastCDC 内容去重优化",
          sourceHarness: "claude-code",
          sourceConversationId: "claude-conv-01",
          sourceDevice: "MacBook-Pro",
          codeCommitSha: "71a2d88",
          codeBranch: "v2",
          tags: ["storage", "r2", "fastcdc"],
          createdAt: hoursAgo(30),
          updatedAt: minsAgo(38),
        },
        turnCount: 41,
        artifactCount: 2,
        mergeCount: 1,
        lastTurnAt: minsAgo(38),
        sessionId: claudeSessionId,
        originDeviceId: "macbook-pro",
        headCount: claudeHeads.length,
        heads: claudeHeads,
        dlpRedactionsCount: 1,
        hasUnhydratedMirror: true,
      },
      {
        projectFingerprint: "huma-4f91a2",
        projectName: "huma",
        meta: {
          schemaVersion: 1,
          id: "sess-codex-proto",
          slug: "codex-protobuf-wire-codec",
          title: "零依赖 Protobuf Wire 编解码器与 Antigravity 索引修复",
          sourceHarness: "codex",
          sourceConversationId: "codex-conv-02",
          sourceDevice: "Mac-Studio",
          codeCommitSha: "d151fb3",
          codeBranch: "main",
          tags: ["protobuf", "antigravity"],
          createdAt: hoursAgo(28),
          updatedAt: hoursAgo(3),
        },
        turnCount: 29,
        artifactCount: 1,
        mergeCount: 1,
        lastTurnAt: hoursAgo(3),
        originDeviceId: "Mac-Studio",
      },
      {
        projectFingerprint: "pi-88c1e0",
        projectName: "pi",
        meta: {
          schemaVersion: 1,
          id: "sess-pi-agent",
          slug: "pi-harness-adapter-bidi",
          title: "Pi / Pi Desktop 双向会话适配器与原生还原测试",
          sourceHarness: "pi",
          sourceConversationId: "pi-conv-03",
          sourceDevice: "Work-MBP",
          codeCommitSha: "87af7c5",
          codeBranch: "main",
          tags: ["pi"],
          createdAt: hoursAgo(32),
          updatedAt: hoursAgo(26),
        },
        turnCount: 19,
        artifactCount: 1,
        mergeCount: 0,
        lastTurnAt: hoursAgo(26),
        originDeviceId: "Work-MBP",
      },
      {
        projectFingerprint: "huma-4f91a2",
        projectName: "huma",
        meta: {
          schemaVersion: 1,
          id: "sess-agy-cli",
          slug: "agy-cli-jetbox-sync",
          title: "agy-cli jetbox_summaries_proto.pb 跨端恢复校验",
          sourceHarness: "agy-cli",
          sourceConversationId: "agycli-conv-04",
          sourceDevice: "MacBook-Pro",
          codeCommitSha: "d151fb3",
          codeBranch: "main",
          tags: ["agy-cli"],
          createdAt: hoursAgo(24),
          updatedAt: hoursAgo(20),
        },
        turnCount: 14,
        artifactCount: 0,
        mergeCount: 0,
        lastTurnAt: hoursAgo(20),
        originDeviceId: "macbook-pro",
      },
    ],
    liveSessions: [
      {
        summary: {
          harness: "antigravity",
          conversationId: "23ff7628-176c-4118-bae2-57091f45ce76",
          title: "Huma 跨平台桌面端与 Magpie 自动更新架构",
          projectPath: "/Users/dev/huma",
          workspacePaths: ["/Users/dev/huma"],
          updatedAt: minsAgo(1),
          stepCount: 70,
          hasTranscript: true,
          hasNativeStore: true,
        },
        projectFingerprint: "huma-4f91a2",
        projectName: "huma",
        syncState: "modified",
        trackedSlug: "antigravity-23ff7628",
        trackedTurnCount: 68,
        trackedUpdatedAt: minsAgo(2),
      },
      {
        summary: {
          harness: "kimi",
          conversationId: "kimi-live-09",
          title: "Kimi 会话导入与 Markdown Diff 渲染梳理",
          projectPath: "/Users/dev/pzds-sc",
          workspacePaths: ["/Users/dev/pzds-sc"],
          updatedAt: minsAgo(5),
          stepCount: 8,
          hasTranscript: true,
        },
        projectFingerprint: "pzds-19b4d0",
        projectName: "pzds-sc",
        syncState: "untracked",
        trackedSlug: null,
        trackedTurnCount: 0,
        trackedUpdatedAt: null,
      },
    ],
    untrackedLiveSessions: [
      {
        summary: {
          harness: "kimi",
          conversationId: "kimi-live-09",
          title: "Kimi 会话导入与 Markdown Diff 渲染梳理",
          projectPath: "/Users/dev/pzds-sc",
          workspacePaths: ["/Users/dev/pzds-sc"],
          updatedAt: minsAgo(5),
          stepCount: 8,
          hasTranscript: true,
        },
        projectFingerprint: "pzds-19b4d0",
        projectName: "pzds-sc",
        syncState: "untracked",
        trackedSlug: null,
        trackedTurnCount: 0,
        trackedUpdatedAt: null,
      },
    ],
  };

  const sessionDetails: Record<string, SessionDetail> = {
    "huma-4f91a2/antigravity-23ff7628": {
      projectFingerprint: "huma-4f91a2",
      sessionId: agySessionId,
      activeHeadId: agyHeads[0].headId,
      heads: agyHeads,
      dlpAuditEvents: dlpAuditEvents.filter((e) => e.sessionId === agySessionId),
      meta: sessionsData.sessions[0].meta,
      context:
        "完成了 Huma v2 纯 Rust SQLite+FTS5 引擎、FastCDC 内容分块去重与 Fork-First 多 Head DAG 架构，支持跨设备与跨 Agent 无损分叉接力。",
      artifacts: [
        {
          relativeName: "conversations/23ff7628.db",
          isBlobPointer: true,
          sizeBytes: 3_565_158,
          artifactKind: "native_mirror",
          hydrated: true,
          dlpStatus: "clean",
          isNativeMirror: true,
          dlpRedacted: false,
        },
        {
          relativeName: "brain/plan.md",
          isBlobPointer: false,
          sizeBytes: 14_540,
          artifactKind: "user",
          hydrated: true,
          dlpStatus: "clean",
          isNativeMirror: false,
          dlpRedacted: false,
        },
        {
          relativeName: "huma-desktop-prototype.html",
          isBlobPointer: false,
          sizeBytes: 49_766,
          artifactKind: "user",
          hydrated: true,
          dlpStatus: "clean",
          isNativeMirror: false,
          dlpRedacted: false,
        },
      ],
      turns: [
        {
          id: "t-066",
          sequence: 66,
          role: "user",
          sourceHarness: "antigravity",
          sourceDevice: "MacBook-Pro",
          createdAt: minsAgo(42),
          content: "你参考一下 magpie 的自动发布 + 客户端更新策略，包括 UI。",
        },
        {
          id: "t-067",
          sequence: 67,
          role: "assistant",
          sourceHarness: "antigravity",
          sourceDevice: "MacBook-Pro",
          createdAt: minsAgo(25),
          content:
            "已引入 draft-then-publish、latest.json 静态清单、SHA256SUMS + SLSA 溯源、Range 断点续传与多版本聚合更新弹窗。",
        },
        {
          id: "t-068",
          sequence: 68,
          role: "user",
          sourceHarness: "antigravity",
          sourceDevice: "MacBook-Pro",
          createdAt: minsAgo(2),
          content: "按不同 agent 查看 session，并查看每条 session 合并上去的记录。",
        },
      ],
      merges: [
        {
          id: "merge-c7ccb69",
          mergedAt: minsAgo(18),
          baseCommit: "71a2d88",
          oursBranch: "main",
          oursCommit: "71a2d88",
          theirsBranch: "device/mac-studio",
          theirsCommit: "9b4e10a",
          strategy: "structural",
          conflictsResolved: [],
          summary: "Union turns by timestamp · 0 lost (+12 turns)",
        },
        {
          id: "merge-f28f3bf",
          mergedAt: hoursAgo(22),
          baseCommit: "87af7c5",
          oursBranch: "main",
          oursCommit: "d151fb3",
          theirsBranch: "device/work-mbp",
          theirsCommit: "87af7c5",
          strategy: "structural",
          conflictsResolved: [
            { topic: "context.md", resolution: "Synthesized both device notes", chosenSide: "synthesized" },
          ],
          summary: "Reconciled context.md & 2 artifacts (+6 turns)",
        },
      ],
      commits: [
        {
          sha: "c7ccb69d8e390c8bf532023a748d38a1d6e1be18",
          shortSha: "c7ccb69",
          parents: ["71a2d883f2bc001c7f1941ae9c2b81a0e922014c", "9b4e10a441ef8d99a01b72c184550c0e1123a812"],
          isMerge: true,
          authoredAt: minsAgo(18),
          authorName: "MacBook-Pro",
          device: "MacBook-Pro",
          fromBranch: "device/mac-studio",
          subject: "Auto-merge device/mac-studio into main (antigravity-23ff7628)",
          turnsDelta: "+12",
          strategy: "Union turns by timestamp · 0 lost",
          filesCount: 4,
        },
        {
          sha: "9b4e10a441ef8d99a01b72c184550c0e1123a812",
          shortSha: "9b4e10a",
          parents: ["71a2d883f2bc001c7f1941ae9c2b81a0e922014c"],
          isMerge: false,
          authoredAt: hoursAgo(2),
          authorName: "Mac-Studio",
          device: "Mac-Studio",
          fromBranch: "device/mac-studio",
          subject: "Snapshot antigravity-23ff7628: CLI scutil proxy & curl fallback",
          turnsDelta: "+9",
          strategy: "Local snapshot",
          filesCount: 3,
        },
      ],
    },
    "huma-4f91a2/claude-r2-parallel-upload": {
      projectFingerprint: "huma-4f91a2",
      sessionId: claudeSessionId,
      activeHeadId: claudeHeads[0].headId,
      heads: claudeHeads,
      dlpAuditEvents: dlpAuditEvents.filter((e) => e.sessionId === claudeSessionId),
      meta: sessionsData.sessions[1].meta,
      context:
        "在 packages/storage/src/cf-r2.ts 引入 manifest.blobs 内存索引消除 N 次远程 exists() 查询，将压缩与加密切换为异步多核并发 6 路传输，并在 triage.ts 自动跳过超大构建产物。",
      artifacts: [
        { relativeName: "transcript.jsonl", isBlobPointer: false, sizeBytes: 190_464 },
        { relativeName: "benchmark-r2.json", isBlobPointer: false, sizeBytes: 22_630 },
      ],
      turns: [
        {
          id: "t-040",
          sequence: 40,
          role: "user",
          sourceHarness: "claude-code",
          sourceDevice: "MacBook-Pro",
          createdAt: hoursAgo(5),
          content: "现在压缩和上传的速度有点慢，需要并行压缩并行上传并甄别内容。",
        },
        {
          id: "t-041",
          sequence: 41,
          role: "assistant",
          sourceHarness: "claude-code",
          sourceDevice: "MacBook-Pro",
          createdAt: hoursAgo(4),
          content:
            "已实现 manifest.blobs 索引 + 6 路并发传输 + 不可压缩媒体直通跳过，端到端上传耗时降低 78%。",
        },
      ],
      merges: [
        {
          id: "merge-71a2d88",
          mergedAt: hoursAgo(4),
          baseCommit: "d151fb3",
          oursBranch: "main",
          oursCommit: "d151fb3",
          theirsBranch: "device/work-mbp",
          theirsCommit: "87af7c5",
          strategy: "structural",
          conflictsResolved: [],
          summary: "Union turns · fast-forward blobs (+14 turns)",
        },
      ],
      commits: [
        {
          sha: "71a2d883f2bc001c7f1941ae9c2b81a0e922014c",
          shortSha: "71a2d88",
          parents: ["d151fb30c849f2a1d28e882a91a44f003cc1198a", "87af7c54b199a0e4d23c1b2980f7730c1824ef01"],
          isMerge: true,
          authoredAt: hoursAgo(4),
          authorName: "MacBook-Pro",
          device: "MacBook-Pro",
          fromBranch: "device/work-mbp",
          subject: "Auto-merge device/work-mbp: R2 6-way parallel upload & triage",
          turnsDelta: "+14",
          strategy: "Union turns · fast-forward blobs",
          filesCount: 3,
        },
      ],
    },
    "huma-4f91a2/codex-protobuf-wire-codec": {
      projectFingerprint: "huma-4f91a2",
      meta: sessionsData.sessions[2].meta,
      context:
        "分析 language_server 2.36.0 侧边栏读取机制，定位 agyhub_summaries_proto.pb 与 21 列 conversation_summaries.db 结构要求，实现零依赖 wire codec 完成跨机器 URI/projectId 重映射。",
      artifacts: [{ relativeName: "proto-wire-notes.md", isBlobPointer: false, sizeBytes: 9_625 }],
      turns: [
        {
          id: "t-028",
          sequence: 28,
          role: "user",
          sourceHarness: "codex",
          sourceDevice: "Mac-Studio",
          createdAt: hoursAgo(20),
          content: "native 方式还不能把消息同步到另一台机器的 Antigravity，做完整真机验证。",
        },
        {
          id: "t-029",
          sequence: 29,
          role: "assistant",
          sourceHarness: "codex",
          sourceDevice: "Mac-Studio",
          createdAt: hoursAgo(19),
          content: "已定位 6 处根因并在隔离实例上验证 GetCascadeTrajectorySteps 100% 恢复 166/166 步。",
        },
      ],
      merges: [],
      commits: [
        {
          sha: "d151fb30c849f2a1d28e882a91a44f003cc1198a",
          shortSha: "d151fb3",
          parents: ["87af7c54b199a0e4d23c1b2980f7730c1824ef01"],
          isMerge: false,
          authoredAt: hoursAgo(19),
          authorName: "Mac-Studio",
          device: "Mac-Studio",
          fromBranch: "main",
          subject: "Snapshot codex-protobuf-wire-codec & agy-cli restore verification",
          turnsDelta: "+11",
          strategy: "Local snapshot",
          filesCount: 6,
        },
      ],
    },
    "pi-88c1e0/pi-harness-adapter-bidi": {
      projectFingerprint: "pi-88c1e0",
      meta: sessionsData.sessions[3].meta,
      context: "为 ~/.pi/agent/sessions 实现 JSONL 会话采集、增量快照与跨机器原生还原。",
      artifacts: [{ relativeName: "session-mapping.json", isBlobPointer: false, sizeBytes: 4_198 }],
      turns: [
        {
          id: "t-018",
          sequence: 18,
          role: "user",
          sourceHarness: "pi",
          sourceDevice: "Work-MBP",
          createdAt: hoursAgo(27),
          content: "现在支持 pi 了吗？",
        },
        {
          id: "t-019",
          sequence: 19,
          role: "assistant",
          sourceHarness: "pi",
          sourceDevice: "Work-MBP",
          createdAt: hoursAgo(26),
          content: "已支持 pi 与 pi-desktop 双向采集与还原。",
        },
      ],
      merges: [],
      commits: [
        {
          sha: "87af7c54b199a0e4d23c1b2980f7730c1824ef01",
          shortSha: "87af7c5",
          parents: [],
          isMerge: false,
          authoredAt: hoursAgo(26),
          authorName: "Work-MBP",
          device: "Work-MBP",
          fromBranch: "device/work-mbp",
          subject: "Initial snapshot: pi-harness-adapter-bidi (6 new adapters)",
          turnsDelta: "+19",
          strategy: "Initial snapshot",
          filesCount: 2,
        },
      ],
    },
    "huma-4f91a2/agy-cli-jetbox-sync": {
      projectFingerprint: "huma-4f91a2",
      meta: sessionsData.sessions[4].meta,
      context: "验证 agy CLI 1.5.20 在新机器上通过 --mode agy-cli 直接列举并续聊远端同步会话。",
      artifacts: [],
      turns: [
        {
          id: "t-014",
          sequence: 14,
          role: "user",
          sourceHarness: "agy-cli",
          sourceDevice: "MacBook-Pro",
          createdAt: hoursAgo(20),
          content: "验证 agy-cli 恢复后的会话列表和续聊能力。",
        },
      ],
      merges: [],
      commits: [
        {
          sha: "d151fb30c849f2a1d28e882a91a44f003cc1198a",
          shortSha: "d151fb3",
          parents: ["87af7c54b199a0e4d23c1b2980f7730c1824ef01"],
          isMerge: false,
          authoredAt: hoursAgo(19),
          authorName: "Mac-Studio",
          device: "Mac-Studio",
          fromBranch: "main",
          subject: "Snapshot codex-protobuf-wire-codec & agy-cli restore verification",
          turnsDelta: "+14",
          strategy: "Local snapshot",
          filesCount: 6,
        },
      ],
    },
  };

  const commitDetails: Record<string, GitCommitDetail> = {
    [commits[0].sha]: {
      commit: commits[0],
      files: [
        { status: "M", path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/turns/0068_macbook_a91f02.json", insertions: 118, deletions: 4, binary: false },
        { status: "A", path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/merges/merge-c7ccb69.yaml", insertions: 16, deletions: 2, binary: false },
        { status: "M", path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/context.md", insertions: 8, deletions: 12, binary: false },
        { status: "A", path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/artifacts/huma-desktop-prototype.html", insertions: 0, deletions: 0, binary: true },
      ],
      rawDiff: `diff --git a/projects/huma-4f91a2/sessions/antigravity-23ff7628/merges/merge-c7ccb69.yaml b/projects/huma-4f91a2/sessions/antigravity-23ff7628/merges/merge-c7ccb69.yaml
@@ -0,0 +1,8 @@
+schemaVersion: 1
+id: merge-c7ccb69
+theirsBranch: device/mac-studio
+strategy: structural
+conflictsResolved: []
+summary: Union turns by timestamp · 0 lost (+12 turns)
diff --git a/projects/huma-4f91a2/sessions/antigravity-23ff7628/context.md b/projects/huma-4f91a2/sessions/antigravity-23ff7628/context.md
@@ -1,2 +1,2 @@
-待补充：GUI 仅支持跳转 GitHub 下载页
+已完成：v0.2.7 Magpie 风格自动发布与客户端更新引擎；当前构建 v0.3.0 跨平台 Tauri v2 桌面端。`,
      semanticDiff: {
        refA: "71a2d88",
        refB: "c7ccb69",
        mergeBase: "71a2d88",
        hasChanges: true,
        totalFilesChanged: 4,
        otherFiles: [],
        rawDiff: "",
        projects: [
          {
            fingerprint: "huma-4f91a2",
            kind: "modified",
            metaBefore: sessionsData.projects[0].meta,
            metaAfter: sessionsData.projects[0].meta,
            sessions: [
              {
                projectFingerprint: "huma-4f91a2",
                sessionSlug: "antigravity-23ff7628",
                kind: "modified",
                title: "Huma 跨平台桌面端与 Magpie 自动更新架构",
                metaBefore: sessionsData.sessions[0].meta,
                metaAfter: sessionsData.sessions[0].meta,
                metaChanges: [],
                turns: [
                  {
                    kind: "added",
                    projectFingerprint: "huma-4f91a2",
                    sessionSlug: "antigravity-23ff7628",
                    filename: "0067_mac-studio_b10c92.json",
                    path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/turns/0067_mac-studio_b10c92.json",
                    before: null,
                    after: sessionDetails["huma-4f91a2/antigravity-23ff7628"].turns[1],
                    contentPreview: "已引入 draft-then-publish、latest.json 静态清单、SHA256SUMS + SLSA 溯源、Range 断点续传与多版本聚合更新弹窗。",
                  },
                  {
                    kind: "added",
                    projectFingerprint: "huma-4f91a2",
                    sessionSlug: "antigravity-23ff7628",
                    filename: "0068_macbook_a91f02.json",
                    path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/turns/0068_macbook_a91f02.json",
                    before: null,
                    after: sessionDetails["huma-4f91a2/antigravity-23ff7628"].turns[2],
                    contentPreview: "按不同 agent 查看 session，并查看每条 session 合并上去的记录。",
                  },
                ],
                artifacts: [
                  {
                    kind: "added",
                    projectFingerprint: "huma-4f91a2",
                    sessionSlug: "antigravity-23ff7628",
                    artifactName: "huma-desktop-prototype.html",
                    path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/artifacts/huma-desktop-prototype.html",
                    isBlobPointer: false,
                    beforeSizeBytes: null,
                    afterSizeBytes: 49_766,
                  },
                ],
                contextChanged: true,
                contextDiff: "+已完成：v0.2.7 Magpie 风格自动发布与客户端更新引擎；当前构建 v0.3.0 跨平台 Tauri v2 桌面端。",
                mergesAdded: [sessionDetails["huma-4f91a2/antigravity-23ff7628"].merges[0]],
              },
            ],
          },
        ],
      },
    },
    [commits[1].sha]: {
      commit: commits[1],
      files: [
        { status: "M", path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/turns/0066_mac-studio_81ff10.json", insertions: 74, deletions: 0, binary: false },
        { status: "M", path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/meta.yaml", insertions: 4, deletions: 4, binary: false },
        { status: "M", path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/context.md", insertions: 8, deletions: 3, binary: false },
      ],
      rawDiff: `diff --git a/projects/huma-4f91a2/sessions/antigravity-23ff7628/meta.yaml b/projects/huma-4f91a2/sessions/antigravity-23ff7628/meta.yaml
@@ -8,4 +8,4 @@
-updatedAt: 2026-12-02T07:10:12Z
-turnCount: 59
+updatedAt: 2026-12-02T07:54:58Z
+turnCount: 68`,
      semanticDiff: {
        refA: "71a2d88",
        refB: "9b4e10a",
        mergeBase: "71a2d88",
        hasChanges: true,
        totalFilesChanged: 3,
        otherFiles: [],
        rawDiff: "",
        projects: [
          {
            fingerprint: "huma-4f91a2",
            kind: "modified",
            metaBefore: sessionsData.projects[0].meta,
            metaAfter: sessionsData.projects[0].meta,
            sessions: [
              {
                projectFingerprint: "huma-4f91a2",
                sessionSlug: "antigravity-23ff7628",
                kind: "modified",
                title: "Huma 跨平台桌面端与 Magpie 自动更新架构",
                metaBefore: sessionsData.sessions[0].meta,
                metaAfter: sessionsData.sessions[0].meta,
                metaChanges: [],
                turns: [
                  {
                    kind: "added",
                    projectFingerprint: "huma-4f91a2",
                    sessionSlug: "antigravity-23ff7628",
                    filename: "0066_mac-studio_81ff10.json",
                    path: "projects/huma-4f91a2/sessions/antigravity-23ff7628/turns/0066_mac-studio_81ff10.json",
                    before: null,
                    after: sessionDetails["huma-4f91a2/antigravity-23ff7628"].turns[0],
                    contentPreview: "记录 macOS 系统代理自动发现与 SOCKS5 回退实现过程。",
                  },
                ],
                artifacts: [],
                contextChanged: true,
                contextDiff: null,
                mergesAdded: [],
              },
            ],
          },
        ],
      },
    },
    [commits[2].sha]: {
      commit: commits[2],
      files: [
        { status: "M", path: "projects/huma-4f91a2/sessions/claude-r2-parallel-upload/turns/0041_macbook_c44d19.json", insertions: 92, deletions: 0, binary: false },
        { status: "A", path: "projects/huma-4f91a2/sessions/claude-r2-parallel-upload/artifacts/benchmark-r2.json", insertions: 17, deletions: 0, binary: false },
        { status: "M", path: "projects/huma-4f91a2/sessions/claude-r2-parallel-upload/context.md", insertions: 0, deletions: 14, binary: false },
      ],
      rawDiff: `diff --git a/projects/huma-4f91a2/sessions/claude-r2-parallel-upload/artifacts/benchmark-r2.json b/projects/huma-4f91a2/sessions/claude-r2-parallel-upload/artifacts/benchmark-r2.json
@@ -0,0 +1,6 @@
+{
+  "concurrency": 6,
+  "beforeMs": 19400,
+  "afterMs": 4120,
+  "speedup": "4.7x"
+}`,
      semanticDiff: {
        refA: "d151fb3",
        refB: "71a2d88",
        mergeBase: "d151fb3",
        hasChanges: true,
        totalFilesChanged: 3,
        otherFiles: [],
        rawDiff: "",
        projects: [
          {
            fingerprint: "huma-4f91a2",
            kind: "modified",
            metaBefore: sessionsData.projects[0].meta,
            metaAfter: sessionsData.projects[0].meta,
            sessions: [
              {
                projectFingerprint: "huma-4f91a2",
                sessionSlug: "claude-r2-parallel-upload",
                kind: "modified",
                title: "Cloudflare R2 并行分片上传与智能内容甄别优化",
                metaBefore: sessionsData.sessions[1].meta,
                metaAfter: sessionsData.sessions[1].meta,
                metaChanges: [],
                turns: [
                  {
                    kind: "added",
                    projectFingerprint: "huma-4f91a2",
                    sessionSlug: "claude-r2-parallel-upload",
                    filename: "0041_macbook_c44d19.json",
                    path: "projects/huma-4f91a2/sessions/claude-r2-parallel-upload/turns/0041_macbook_c44d19.json",
                    before: null,
                    after: sessionDetails["huma-4f91a2/claude-r2-parallel-upload"].turns[1],
                    contentPreview: "已实现 manifest.blobs 索引 + 6 路并发传输，端到端上传耗时降低 78%。",
                  },
                ],
                artifacts: [
                  {
                    kind: "added",
                    projectFingerprint: "huma-4f91a2",
                    sessionSlug: "claude-r2-parallel-upload",
                    artifactName: "benchmark-r2.json",
                    path: "projects/huma-4f91a2/sessions/claude-r2-parallel-upload/artifacts/benchmark-r2.json",
                    isBlobPointer: false,
                    beforeSizeBytes: null,
                    afterSizeBytes: 22_630,
                  },
                ],
                contextChanged: false,
                contextDiff: null,
                mergesAdded: [sessionDetails["huma-4f91a2/claude-r2-parallel-upload"].merges[0]],
              },
            ],
          },
        ],
      },
    },
    [commits[3].sha]: {
      commit: commits[3],
      files: [
        { status: "M", path: "projects/huma-4f91a2/sessions/codex-protobuf-wire-codec/turns/0029_mac-studio_71cc20.json", insertions: 120, deletions: 11, binary: false },
        { status: "A", path: "projects/huma-4f91a2/sessions/agy-cli-jetbox-sync/turns/0014_macbook_3319ab.json", insertions: 95, deletions: 20, binary: false },
      ],
      rawDiff: `diff --git a/projects/huma-4f91a2/sessions/codex-protobuf-wire-codec/artifacts/proto-wire-notes.md b/projects/huma-4f91a2/sessions/codex-protobuf-wire-codec/artifacts/proto-wire-notes.md
@@ -1,2 +1,4 @@
 # Antigravity Native Sync Verified
+- language_server 2.36.0: 0 corrupt_on_open
+- GetCascadeTrajectorySteps: 166/166 loaded`,
      semanticDiff: {
        refA: "87af7c5",
        refB: "d151fb3",
        mergeBase: "87af7c5",
        hasChanges: true,
        totalFilesChanged: 6,
        otherFiles: [],
        rawDiff: "",
        projects: [
          {
            fingerprint: "huma-4f91a2",
            kind: "modified",
            metaBefore: sessionsData.projects[0].meta,
            metaAfter: sessionsData.projects[0].meta,
            sessions: [
              {
                projectFingerprint: "huma-4f91a2",
                sessionSlug: "codex-protobuf-wire-codec",
                kind: "modified",
                title: "零依赖 Protobuf Wire 编解码器与 Antigravity 索引修复",
                metaBefore: sessionsData.sessions[2].meta,
                metaAfter: sessionsData.sessions[2].meta,
                metaChanges: [],
                turns: [
                  {
                    kind: "added",
                    projectFingerprint: "huma-4f91a2",
                    sessionSlug: "codex-protobuf-wire-codec",
                    filename: "0029_mac-studio_71cc20.json",
                    path: "projects/huma-4f91a2/sessions/codex-protobuf-wire-codec/turns/0029_mac-studio_71cc20.json",
                    before: null,
                    after: sessionDetails["huma-4f91a2/codex-protobuf-wire-codec"].turns[1],
                    contentPreview: "验证 language_server 2.36.0 166/166 步完整加载。",
                  },
                ],
                artifacts: [
                  {
                    kind: "added",
                    projectFingerprint: "huma-4f91a2",
                    sessionSlug: "codex-protobuf-wire-codec",
                    artifactName: "proto-wire-notes.md",
                    path: "projects/huma-4f91a2/sessions/codex-protobuf-wire-codec/artifacts/proto-wire-notes.md",
                    isBlobPointer: false,
                    beforeSizeBytes: null,
                    afterSizeBytes: 9_625,
                  },
                ],
                contextChanged: false,
                contextDiff: null,
                mergesAdded: [],
              },
              {
                projectFingerprint: "huma-4f91a2",
                sessionSlug: "agy-cli-jetbox-sync",
                kind: "added",
                title: "agy-cli jetbox_summaries_proto.pb 跨端恢复校验",
                metaBefore: null,
                metaAfter: sessionsData.sessions[4].meta,
                metaChanges: [],
                turns: [],
                artifacts: [],
                contextChanged: true,
                contextDiff: null,
                mergesAdded: [],
              },
            ],
          },
        ],
      },
    },
    [commits[4].sha]: {
      commit: commits[4],
      files: [
        { status: "A", path: "projects/pi-88c1e0/sessions/pi-harness-adapter-bidi/turns/0019_work-mbp_0911fe.json", insertions: 82, deletions: 0, binary: false },
        { status: "A", path: "projects/pi-88c1e0/sessions/pi-harness-adapter-bidi/meta.yaml", insertions: 12, deletions: 0, binary: false },
      ],
      rawDiff: `diff --git a/projects/pi-88c1e0/sessions/pi-harness-adapter-bidi/meta.yaml b/projects/pi-88c1e0/sessions/pi-harness-adapter-bidi/meta.yaml
@@ -0,0 +1,4 @@
+slug: pi-harness-adapter-bidi
+sourceHarness: pi
+sourceDevice: Work-MBP
+turnCount: 19`,
      semanticDiff: {
        refA: "",
        refB: "87af7c5",
        mergeBase: null,
        hasChanges: true,
        totalFilesChanged: 2,
        otherFiles: [],
        rawDiff: "",
        projects: [
          {
            fingerprint: "pi-88c1e0",
            kind: "added",
            metaBefore: null,
            metaAfter: sessionsData.projects[1].meta,
            sessions: [
              {
                projectFingerprint: "pi-88c1e0",
                sessionSlug: "pi-harness-adapter-bidi",
                kind: "added",
                title: "Pi / Pi Desktop 双向会话适配器与原生还原测试",
                metaBefore: null,
                metaAfter: sessionsData.sessions[3].meta,
                metaChanges: [],
                turns: [],
                artifacts: [
                  {
                    kind: "added",
                    projectFingerprint: "pi-88c1e0",
                    sessionSlug: "pi-harness-adapter-bidi",
                    artifactName: "session-mapping.json",
                    path: "projects/pi-88c1e0/sessions/pi-harness-adapter-bidi/artifacts/session-mapping.json",
                    isBlobPointer: false,
                    beforeSizeBytes: null,
                    afterSizeBytes: 4_198,
                  },
                ],
                contextChanged: true,
                contextDiff: null,
                mergesAdded: [],
              },
            ],
          },
        ],
      },
    },
  };

  return {
    bootstrap: {
      initialized: true,
      onboardingCompleted: !forceOnboarding,
      humaHome: "~/.huma",
      repoDir: "~/.huma/v2",
      appVersion: "2.0.0",
      cliVersion: null,
      platform: "macos",
      arch: "arm64",
      locale: defaultLocale,
      savedLanguage: defaultLocale,
      v2Engine: true,
      v1RepoExists: true,
      v2Migrated: false,
      migrationPromptNeeded: forceMigratePrompt,
    },
    config: {
      schemaVersion: 1,
      deviceId: "macbook-pro",
      deviceName: "MacBook-Pro",
      defaultBranch: "main",
      autoSync: true,
      defaultRemote: "origin",
      language: defaultLocale,
      closeToTray: true,
      idleSeconds: 45,
      intervalSeconds: 10,
      resourceProfile: "balanced",
      update: {
        autoCheck: true,
        checkIntervalHours: 6,
        autoDownload: true,
        mirror: "",
        proxy: "",
        snoozedUntil: null,
        skippedVersion: null,
      },
      harnesses: Object.fromEntries(
        harnesses.map((h) => [
          h.harness,
          {
            detected: h.detected,
            enabled: h.enabled,
            autoMirror: Boolean(h.autoMirror),
            dataDir: h.dataDir,
          },
        ]),
      ),
      remotes: Object.fromEntries(
        remotes.map((r) => [
          r.name,
          {
            url: r.url,
            kind: r.kind,
            endpoint: r.endpoint,
            region: r.region,
            accountId: r.accountId,
            updatedAt: r.updatedAt,
          },
        ]),
      ),
      createdAt: hoursAgo(120),
      updatedAt: minsAgo(2),
    },
    status: {
      humaHome: "~/.huma",
      deviceId: "macbook-pro",
      branch: "main",
      headCommit: commits[0].sha,
      headShortSha: commits[0].shortSha,
      isClean: true,
      totalProjects: 3,
      totalSessions: sessionsData.sessions.length,
      pendingFilesCount: 0,
      detectedHarnesses: Object.fromEntries(
        harnesses.map((h) => [
          h.harness,
          {
            detected: h.detected,
            enabled: h.enabled,
            autoMirror: Boolean(h.autoMirror),
            dataDir: h.dataDir,
          },
        ]),
      ),
      liveSessionsCount: sessionsData.liveSessions.length,
    },
    harnesses,
    daemon: {
      running: true,
      stalePidCleaned: false,
      pid: 48291,
      logPath: "~/.huma/v2/sync.log",
      state: {
        status: "running",
        pid: 48291,
        startedAt: hoursAgo(8),
        stoppedAt: null,
        intervalMs: 10_000,
        remoteName: "origin",
        autoPush: true,
        totalTicks: 412,
        totalCommits: 19,
        totalSyncs: 14,
        lastTickAt: minsAgo(1),
        lastSync: {
          at: minsAgo(2),
          ingestedCreated: 0,
          ingestedUpdated: 1,
          turnsAdded: 12,
          artifactsWritten: 1,
          committed: true,
          commitSha: commits[0].sha,
          remoteName: "origin",
          pushed: true,
          pulled: true,
          diverged: false,
        },
        lastError: null,
        phase: forceDemoPull ? "pulling" : forceDemoUpload ? "uploading" : "idle",
        paused: false,
        idleSeconds: 45,
        pendingUpload: forceDemoUpload,
        pendingUploadCommits: forceDemoUpload ? 14 : 0,
        pendingUploadSessions: forceDemoUpload ? 2 : 0,
        lastActivityAt: minsAgo(3),
        lastUploadAt: minsAgo(2),
        lastPullAt: minsAgo(2),
        lastPullSessions: 2,
        lastPullTurns: 48,
        remoteSessionsCount: 2,
        remoteDevicesCount: 2,
        uploadProgress: forceDemoUpload
          ? {
              remoteName: "origin",
              stage: "uploading",
              completedObjects: 112,
              totalObjects: 160,
              completedBytes: 44_900_000,
              totalBytes: 66_500_000,
              completedEvents: 38,
              totalEvents: 52,
              waveIndex: 5,
              totalWaves: 6,
              detail: null,
            }
          : null,
        pullProgress: forceDemoPull
          ? {
              remoteName: "origin",
              stage: "downloading-packs",
              completedWaves: 3,
              totalWaves: 10,
              completedObjects: 48,
              totalObjects: 120,
              downloadedBytes: 128_000_000,
              totalBytes: 384_000_000,
              pulledEvents: 86,
              pulledSessions: 42,
              pulledTurns: 618,
              remoteDevices: 2,
            }
          : null,
        activeRemote: forceDemoPull || forceDemoUpload ? "origin" : null,
        trackedSessionsCount: 5,
        lastSyncNowNonce: null,
      },
    },
    daemonLogs: [
      "2026-12-03T17:54:12Z [sync] pure-rust v2 engine watching 10 enabled harnesses (SQLite WAL + FTS5)",
      "2026-12-03T17:55:04Z [ingest] detected WAL update in ~/.gemini/antigravity/conversations/23ff7628.db",
      "2026-12-03T17:55:06Z [cas] chunked native mirror via FastCDC+Zstd (3.4 MB -> 1.1 MB, 72% deduped)",
      "2026-12-03T17:55:51Z [idle] HIDIdleTime=45.2s >= 45s threshold -> pushing Per-Writer WAL to origin (r2://huma-storage/main)",
      "2026-12-03T17:55:52Z [pull] merged head-pc2-claude from writers/mac-studio/wal (0 lock contention)",
      "2026-12-03T17:55:53Z [push] uploaded 2 encrypted objects (HUMAENC2+Zstd, 412 KB -> 109 KB) in 0.41s",
      "2026-12-03T17:55:53Z [sync] phase=idle pendingOutbox=0 trackedSessions=5",
    ],
    autostart: {
      appAutostartEnabled: true,
      daemonLaunchAgentSupported: true,
      daemonLaunchAgentInstalled: true,
      daemonLaunchAgentLoaded: true,
    },
    permissions: {
      platform: "macos",
      onboardingCompleted: !forceOnboarding,
      fullDiskAccess: "not_granted",
      loginItemEnabled: true,
      anyDirectoryDenied: false,
      directories: [
        { id: "huma", label: "Huma", path: "~/.huma", status: "readable" },
        { id: "gemini", label: "Antigravity / Gemini", path: "~/.gemini", status: "readable" },
        { id: "claude", label: "Claude Code", path: "~/.claude", status: "readable" },
        { id: "codex", label: "Codex", path: "~/.codex", status: "readable" },
        { id: "pi", label: "Pi", path: "~/.pi", status: "readable" },
        { id: "kimi", label: "Kimi", path: "~/.kimi", status: "readable" },
        { id: "zcode", label: "ZCode", path: "~/.zcode", status: "not_found" },
        { id: "workbuddy", label: "WorkBuddy", path: "~/.workbuddy", status: "not_found" },
      ],
      requestedAuxiliaryPermissions: [],
    },
    sessionsData,
    sessionDetails,
    dlpAuditEvents,
    migrationStatus: {
      v1RepoExists: true,
      v1HomePath: "~/.huma/repo",
      v2HomePath: "~/.huma/v2",
      migrated: false,
      report: null,
    },
    gitRefs: {
      headBranch: "main",
      headCommit: commits[0].sha,
      isClean: true,
      localBranches: [
        {
          name: "main",
          isCurrent: true,
          commitSha: commits[0].sha,
          shortSha: commits[0].shortSha,
          subject: commits[0].subject,
          committedAt: commits[0].authoredAt,
          isDeviceBranch: false,
          upstream: "origin/main",
          ahead: 0,
          behind: 0,
        },
        {
          name: "device/mac-studio",
          isCurrent: false,
          commitSha: commits[1].sha,
          shortSha: commits[1].shortSha,
          subject: commits[1].subject,
          committedAt: commits[1].authoredAt,
          isDeviceBranch: true,
          upstream: "origin/device/mac-studio",
          ahead: 1,
          behind: 0,
        },
        {
          name: "device/work-mbp",
          isCurrent: false,
          commitSha: commits[4].sha,
          shortSha: commits[4].shortSha,
          subject: commits[4].subject,
          committedAt: commits[4].authoredAt,
          isDeviceBranch: true,
          ahead: 0,
          behind: 3,
        },
      ],
      remoteBranches: [
        {
          remote: "origin",
          name: "main",
          fullName: "origin/main",
          commitSha: commits[0].sha,
          shortSha: commits[0].shortSha,
          subject: commits[0].subject,
          committedAt: commits[0].authoredAt,
          isDeviceBranch: false,
        },
        {
          remote: "origin",
          name: "device/mac-studio",
          fullName: "origin/device/mac-studio",
          commitSha: commits[1].sha,
          shortSha: commits[1].shortSha,
          subject: commits[1].subject,
          committedAt: commits[1].authoredAt,
          isDeviceBranch: true,
        },
      ],
      checkpoints: [
        {
          name: "v0.2.7",
          tagName: "checkpoint/v0.2.7",
          commitSha: commits[0].sha,
          shortSha: commits[0].shortSha,
          subject: commits[0].subject,
          createdAt: commits[0].authoredAt,
        },
        {
          name: "native-sync-ok",
          tagName: "checkpoint/native-sync-ok",
          commitSha: commits[3].sha,
          shortSha: commits[3].shortSha,
          subject: commits[3].subject,
          createdAt: commits[3].authoredAt,
        },
      ],
    },
    commits,
    commitDetails,
    remotes: forceDemoLocal ? [] : remotes,
    remoteQuotas: {
      origin: {
        remoteName: "origin",
        remoteUrl: "r2://huma-storage/main",
        kind: "s3",
        supported: true,
        measuredAt: minsAgo(1),
        manifestGeneration: 14,
        totalUsedBytes: 1_426_000_000,
        bundlesBytes: 482_000_000,
        bundleCount: 7,
        activeBundlesBytes: 353_200_000,
        supersededBundlesBytes: 128_800_000,
        supersededBundleCount: 5,
        blobsBytes: 943_982_000,
        blobCount: 18,
        referencedBlobsBytes: 888_782_000,
        orphanBlobsBytes: 55_200_000,
        orphanBlobCount: 3,
        manifestBytes: 18_000,
        reclaimableBytes: 184_000_000,
        activeRefCount: 2,
        oldestBlobAt: hoursAgo(96),
        newestBundleAt: minsAgo(2),
        freeTier: {
          provider: "cloudflare-r2",
          storageLimitBytes: 10_000_000_000,
          safeRecommendedCapBytes: 9_500_000_000,
          classALimitMonthly: 1_000_000,
          classBLimitMonthly: 10_000_000,
          usagePercent: 14.26,
        },
        policy: {
          preset: "r2-free",
          maxBytes: 9_500_000_000,
          warnPercent: 80,
          onExceed: "rotate",
          rotate: {
            compactBundles: true,
            keepRecentBundles: 2,
            pruneOrphanBlobs: true,
            evictOldestBlobs: false,
            targetPercent: 80,
          },
        },
        capUsagePercent: 15.0,
        overWarning: false,
        overCap: false,
        unfetchedRefs: [],
        packsBytes: 353_200_000,
        chunksBytes: 943_982_000,
        walsBytes: 128_800_000,
        epochsBytes: 18_000,
        walCount: 14,
        epochCount: 2,
        packfilesBytes: 142_000_000,
        packfileCount: 18,
      },
    },
    localCoalescePending: {
      snapshotsRemoved: 34,
      identicalSnapshotsRemoved: 27,
      outboxEventsPruned: 118,
      orphanPacksRemoved: 29,
      orphanChunksRemoved: 42,
      bytesReclaimed: 18_640_000,
    },
    tools: {
      git: false,
      humaCli: false,
      humaCliPath: null,
      wrangler: false,
      rclone: true,
      gdriveOauthReady: true,
    },
    updateState: {
      phase: "upToDate",
      currentVersion: "2.0.0",
      latestVersion: "2.0.0",
      tagName: "v2.0.0",
      releaseUrl: "https://github.com/langchou/huma/releases/tag/v0.3.3",
      publishedAt: minsAgo(35),
      assetSizeBytes: 19_293_798,
      bytesDownloaded: 19_293_798,
      totalBytes: 19_293_798,
      bytesPerSecond: 6_710_886,
      lastCheckedAt: minsAgo(10),
      snoozedUntil: null,
      skippedVersion: null,
      canSelfUpdate: true,
      stackedCount: 4,
      firstNewVersion: "0.3.0",
      recentReleases: DEMO_RECENT_RELEASES,
    },
    skillInstalled: true,
    demoRemotePullApplied: false,
  };
}
