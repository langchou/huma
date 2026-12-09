export type HarnessType =
  | "antigravity"
  | "agy-cli"
  | "claude-code"
  | "claude-desktop"
  | "codex"
  | "gemini-cli"
  | "kimi"
  | "zcode"
  | "pi"
  | "pi-desktop"
  | "omp"
  | "stepcode"
  | "raft"
  | "cindy"
  | "workbuddy"
  | "workbuddy-ai"
  | "codebuddy"
  | "opencode"
  | "cursor"
  | "cline"
  | "droid"
  | "grok"
  | "qoder"
  | "qoder-cn"
  | "dsh"
  | "hermes"
  | "devin"
  | "minimax-code"
  | "dim"
  | "liveagent"
  | "alma"
  | "openmausbot"
  | "catpaw"
  | "t3code"
  | "manual";

export type Locale = "en" | "zh-CN";
export type LanguagePreference = Locale | "auto";
export type ThemePreference = "system" | "light" | "dark";
export type ResourceProfile = "eco" | "balanced" | "fast";
export type NavView =
  | "overview"
  | "agents"
  | "sessions"
  | "history"
  | "remotes"
  | "tailscale"
  | "settings";
export type SettingsTab = "general" | "daemon" | "agents" | "permissions" | "updates";
export type PermissionPane = "fullDiskAccess" | "loginItems" | "privacySecurity";
export type DirectoryAccessStatus = "readable" | "permission_denied" | "not_found";
export type FullDiskAccessState = "granted" | "not_granted" | "not_applicable";
export type RemoteKind =
  | "cf-r2"
  | "gdrive"
  | "s3"
  | "oss"
  | "webdav"
  | "git"
  | "local"
  | "rclone";
export type RemoteProvider =
  | "r2"
  | "cf-r2"
  | "gdrive"
  | "s3"
  | "oss"
  | "webdav"
  | "git-remote"
  | "local-folder"
  | "rclone";
export type RemoteProviderPreset = RemoteProvider;
export type HydrationMode = "on-demand" | "eager";
export type EncTier = "none" | "e2ee-passphrase" | "e2ee-x25519";

export interface IpcError {
  code: string;
  message: string;
  detail?: string;
}

export interface AppBootstrap {
  initialized: boolean;
  onboardingCompleted: boolean;
  humaHome: string;
  repoDir: string;
  appVersion: string;
  cliVersion?: string | null;
  platform: "macos" | "windows" | "linux";
  arch: string;
  locale: Locale;
  savedLanguage: Locale | null;
  closeToTray?: boolean;
  v2Engine?: boolean;
  v1RepoExists?: boolean;
  v2Migrated?: boolean;
  migrationPromptNeeded?: boolean;
}

export interface DirectoryAccessEntry {
  id: string;
  label: string;
  path: string;
  status: DirectoryAccessStatus;
}

export interface PermissionsStatusReport {
  platform: "macos" | "windows" | "linux";
  onboardingCompleted: boolean;
  fullDiskAccess: FullDiskAccessState;
  loginItemEnabled: boolean;
  anyDirectoryDenied: boolean;
  directories: DirectoryAccessEntry[];
  requestedAuxiliaryPermissions: string[];
}

export interface OpenPermissionSettingsResponse {
  opened: boolean;
  pane: string;
  message?: string | null;
}

export interface CompleteOnboardingRequest {
  startDaemon?: boolean;
  enableAutostart?: boolean;
  initIfNeeded?: boolean;
  harnessOverrides?: Partial<Record<HarnessType, boolean>>;
}

export interface CompleteOnboardingResponse {
  onboardingCompleted: boolean;
  initialized: boolean;
  daemonStarted: boolean;
  autostartEnabled: boolean;
}

export interface ResetOnboardingResponse {
  onboardingCompleted: boolean;
}

export type UninstallPlanItemKind = "daemon" | "autostart" | "app" | "cache" | "cli" | "data";

export interface UninstallOptions {
  removeCli: boolean;
  purgeData: boolean;
}

export interface UninstallPlanItem {
  kind: UninstallPlanItemKind;
  label: string;
  path: string;
  exists: boolean;
}

export interface UninstallPreviewResponse {
  items: UninstallPlanItem[];
  appBundlePath: string | null;
  humaHome: string;
  dataSizeBytes: number;
}

export interface UninstallExecuteResponse {
  started: boolean;
  removedImmediately: string[];
  scheduledForExit: string[];
}

export type AutoMirrorMode = "off" | "same-harness" | "cross-agent";

export interface HarnessConfigEntry {
  detected: boolean;
  enabled: boolean;
  autoMirror?: boolean;
  autoMirrorMode?: AutoMirrorMode;
  dataDir: string | null;
  detectedAt?: string;
}

export type RemoteQuotaPreset = "r2-free" | "gdrive-free" | "custom" | "unlimited";
export type RemoteQuotaExceedAction = "rotate" | "block" | "warn";

export interface RemoteRotatePolicy {
  compactBundles?: boolean;
  keepRecentBundles?: number;
  pruneOrphanBlobs?: boolean;
  evictOldestBlobs?: boolean;
  maxAgeDays?: number | null;
  targetPercent?: number;
}

export interface RemoteQuotaPolicy {
  preset?: RemoteQuotaPreset;
  maxBytes?: number | null;
  warnPercent?: number;
  onExceed?: RemoteQuotaExceedAction;
  rotate?: RemoteRotatePolicy;
}

export type FreeTierProvider = "cloudflare-r2" | "google-drive";

export interface RemoteFreeTierInfo {
  provider: FreeTierProvider;
  storageLimitBytes: number;
  safeRecommendedCapBytes: number;
  classALimitMonthly?: number;
  classBLimitMonthly?: number;
  usagePercent: number;
}

export type FreeTierStatus = RemoteFreeTierInfo;
export type CloudflareR2FreeTierStatus = RemoteFreeTierInfo;

export interface ProviderStorageQuota {
  provider: string;
  totalBytes: number | null;
  usedBytes: number | null;
  freeBytes: number | null;
  trashedBytes?: number | null;
  unlimited?: boolean;
  source?: string;
}

export interface RemoteQuotaReport {
  remoteName: string;
  remoteUrl: string;
  kind: string;
  supported: boolean;
  reason?: string;
  measuredAt: string;
  manifestGeneration: number;
  totalUsedBytes: number;
  bundlesBytes: number;
  bundleCount: number;
  activeBundlesBytes: number;
  supersededBundlesBytes: number;
  supersededBundleCount: number;
  blobsBytes: number;
  blobCount: number;
  referencedBlobsBytes: number;
  orphanBlobsBytes: number;
  orphanBlobCount: number;
  manifestBytes: number;
  reclaimableBytes: number;
  activeRefCount: number;
  oldestBlobAt?: string | null;
  newestBundleAt?: string | null;
  freeTier: RemoteFreeTierInfo | null;
  providerTotalBytes?: number | null;
  providerUsedBytes?: number | null;
  providerFreeBytes?: number | null;
  providerUnlimited?: boolean;
  providerQuota?: ProviderStorageQuota | null;
  policy: RemoteQuotaPolicy;
  capUsagePercent: number | null;
  overWarning: boolean;
  overCap: boolean;
  unfetchedRefs: string[];
  // Optional Huma v2 CAS/WAL & Plan C Packfile storage breakdown fields
  packsBytes?: number;
  chunksBytes?: number;
  walsBytes?: number;
  epochsBytes?: number;
  walCount?: number;
  epochCount?: number;
  packfilesBytes?: number;
  packfileCount?: number;
  // Optional server/disk quota cache metadata
  cachedAt?: string | null;
  fromCache?: boolean;
}

export interface RemoteRotateResult {
  remoteName: string;
  dryRun: boolean;
  beforeBytes: number;
  afterBytes: number;
  freedBytes: number;
  compactedBundleKey?: string | null;
  bundlesRemoved: number;
  bundlesFreedBytes: number;
  orphanBlobsRemoved: number;
  orphanBlobsFreedBytes: number;
  evictedBlobsRemoved: number;
  evictedBlobsFreedBytes: number;
  skippedUnfetchedRefs: string[];
  quotaAfter: RemoteQuotaReport;
}

export interface RemoteConfigEntry {
  url: string;
  kind: RemoteKind;
  endpoint?: string;
  region?: string;
  accountId?: string;
  hydrationMode?: HydrationMode;
  encTier?: EncTier;
  quota?: RemoteQuotaPolicy;
  updatedAt: string;
}

export interface HumaUpdateConfig {
  mirror?: string | null;
  proxy?: string | null;
  autoCheck?: boolean;
  checkIntervalHours?: number;
  autoDownload?: boolean;
  snoozedUntil?: string | null;
  skippedVersion?: string | null;
  [key: string]: unknown;
}

export interface HumaConfig {
  schemaVersion: number;
  deviceId: string;
  deviceName: string;
  defaultBranch: string;
  autoSync: boolean;
  defaultRemote: string | null;
  language?: Locale;
  update?: HumaUpdateConfig;
  harnesses: Partial<Record<HarnessType, HarnessConfigEntry>>;
  remotes: Record<string, RemoteConfigEntry>;
  createdAt: string;
  updatedAt: string;
  // Optional desktop-specific preferences preserved in config.json
  closeToTray?: boolean;
  idleSeconds?: number;
  intervalSeconds?: number;
  resourceProfile?: ResourceProfile;
  [key: string]: unknown;
}

export interface ConfigPatch {
  deviceName?: string;
  defaultBranch?: string;
  autoSync?: boolean;
  defaultRemote?: string | null;
  update?: HumaUpdateConfig;
  closeToTray?: boolean;
  idleSeconds?: number;
  intervalSeconds?: number;
  resourceProfile?: ResourceProfile;
}

export interface InitHumaResult {
  alreadyInitialized: boolean;
  config: HumaConfig;
  headCommit: string | null;
}

export interface StatusReport {
  humaHome: string;
  deviceId: string;
  branch: string | null;
  headCommit: string | null;
  headShortSha: string | null;
  isClean: boolean;
  totalProjects: number;
  totalSessions: number;
  pendingFilesCount: number;
  detectedHarnesses: Record<string, HarnessConfigEntry>;
  liveSessionsCount: number;
}

export interface DetectedHarnessInfo {
  harness: HarnessType;
  displayName: string;
  detected: boolean;
  enabled: boolean;
  dataDir: string | null;
  autoMirror?: boolean;
  autoMirrorMode?: AutoMirrorMode;
  supportsCrossAgentMirror?: boolean;
  supportsNativeAutoMirror?: boolean;
  pendingAntigravityRestart?: boolean;
  mirroredSessionsCount?: number;
}

export interface AutoMirrorProgressEvent {
  harness: HarnessType;
  completed: number;
  total: number;
  mirrored: number;
  active: boolean;
}

export interface AutoMirrorRunReport {
  mirroredCount: number;
  skippedCount: number;
  failedCount: number;
  byHarness: Record<string, number>;
  pendingAntigravityRestart?: boolean;
}

export interface ClearAutoMirrorReport {
  harness: HarnessType;
  removedCount: number;
  keptModifiedCount: number;
  freedBytes: number;
  antigravityRunning?: boolean;
}

export interface DetectHarnessesResult {
  harnesses: DetectedHarnessInfo[];
}

export interface SetupAntigravitySkillResult {
  action: "installed" | "uninstalled" | "not_installed";
  skillPath: string;
}

export type DaemonPhase =
  | "idle"
  | "watching"
  | "snapshotting"
  | "pulling"
  | "uploading"
  | "paused"
  | "error";

export interface DaemonSyncSummary {
  at: string;
  timestamp?: string;
  ok?: boolean;
  trigger?: string;
  ingestedCreated: number;
  ingestedUpdated: number;
  turnsAdded: number;
  artifactsWritten: number;
  committed: boolean;
  commitSha: string | null;
  remoteName: string | null;
  pushed: boolean;
  pulled: boolean;
  eventsPulled?: number;
  turnsIndexed?: number;
  diverged: boolean;
  deviceBranchCreated?: string;
  error?: string | null;
}

export type PullProgressStage =
  | "listing"
  | "downloading-wal"
  | "downloading-packs"
  | "applying"
  | (string & {});

export interface PullProgressReport {
  remoteName: string;
  stage: PullProgressStage;
  completedWaves: number;
  totalWaves: number;
  completedObjects: number;
  totalObjects: number;
  downloadedBytes: number;
  totalBytes: number;
  pulledEvents: number;
  pulledSessions: number;
  pulledTurns: number;
  remoteDevices: number;
}

export interface SyncPulledEvent {
  remoteName: string;
  pulledSessions: number;
  pulledTurns: number;
  completedWaves: number;
  totalWaves: number;
}

export interface UploadProgressReport {
  remoteName: string;
  stage: "preparing" | "uploading" | "committing";
  completedObjects: number;
  totalObjects: number;
  completedBytes: number;
  totalBytes: number;
  completedEvents: number;
  totalEvents: number;
  waveIndex: number;
  totalWaves: number;
  detail?: string | null;
}

export interface DaemonState {
  status: "running" | "stopped";
  pid: number | null;
  startedAt: string | null;
  stoppedAt: string | null;
  intervalMs: number;
  remoteName: string | null;
  autoPush: boolean;
  totalTicks: number;
  totalCommits: number;
  totalSyncs: number;
  lastTickAt: string | null;
  lastSync: DaemonSyncSummary | null;
  lastError: string | null;
  phase: DaemonPhase;
  paused: boolean;
  idleSeconds: number;
  pendingUpload: boolean;
  pendingUploadCommits: number;
  pendingUploadSessions?: number;
  lastActivityAt: string | null;
  lastUploadAt: string | null;
  trackedSessionsCount: number;
  lastSyncNowNonce: string | null;
  uploadProgress?: UploadProgressReport | null;
  pullProgress?: PullProgressReport | null;
  lastPullAt?: string | null;
  lastPullSessions?: number;
  lastPullTurns?: number;
  remoteSessionsCount?: number;
  remoteDevicesCount?: number;
  activeRemote?: string | null;
}

export interface DaemonStatusReport {
  running: boolean;
  stalePidCleaned: boolean;
  pid: number | null;
  state: DaemonState | null;
  logPath: string;
}

export interface DaemonStopResult {
  stopped: boolean;
  wasRunning: boolean;
  pid: number | null;
}

export interface DaemonPauseResult {
  running: boolean;
  pid: number | null;
  paused: boolean;
  state: DaemonState | null;
}

export interface DaemonSyncNowResult {
  mode: "daemon" | "direct";
  triggered: boolean;
  completed: boolean;
  alreadyInProgress?: boolean;
  pid: number | null;
  summary: DaemonSyncSummary | null;
  state: DaemonState | null;
}

export interface DaemonLogsResult {
  logPath: string;
  lines: string[];
}

export interface AutostartStatus {
  appAutostartEnabled: boolean;
  daemonLaunchAgentSupported: boolean;
  daemonLaunchAgentInstalled: boolean;
  daemonLaunchAgentLoaded: boolean | null;
}

export interface ProjectMeta {
  schemaVersion: number;
  fingerprint: string;
  name: string;
  kind: "git" | "directory" | "global";
  gitRootCommit: string | null;
  gitRemoteUrl: string | null;
  harnesses: HarnessType[];
  createdAt: string;
  updatedAt: string;
}

export interface ProjectSummary {
  meta: ProjectMeta;
  sessionCount: number;
  localPaths: string[];
}

export interface SessionMeta {
  schemaVersion: number;
  id: string;
  slug: string;
  title: string;
  sourceHarness: HarnessType;
  sourceConversationId: string | null;
  sourceDevice: string;
  codeCommitSha: string | null;
  codeBranch: string | null;
  tags: string[];
  metadata?: Record<string, unknown>;
  createdAt: string;
  updatedAt: string;
}

export type SessionHeadStatus = "active" | "archived" | "synthesized";

export interface SessionHeadSummary {
  headId: string;
  sessionId: string;
  ownerDeviceId: string;
  harness: HarnessType;
  sourceConversationId?: string | null;
  headSnapshotHash?: string | null;
  tipTurnHash?: string | null;
  forkedFromHeadId?: string | null;
  forkedFromTurnHash?: string | null;
  forkReason?: string | null;
  status: SessionHeadStatus;
  turnCount: number;
  artifactCount: number;
  hasNativeMirror: boolean;
  nativeMirrorHydrated: boolean;
  nativeMirrorRedacted: boolean;
  lastTurnAt?: string | null;
  updatedAt: string;
}

export type DlpTargetKind = "turn" | "user_artifact" | "native_mirror";
export type DlpActionTaken = "redacted" | "stripped" | "blocked" | "warned";

export interface DlpAuditEvent {
  id: string;
  sessionId: string;
  headId: string;
  targetKind: DlpTargetKind;
  targetRef: string;
  ruleId: string;
  actionTaken: DlpActionTaken;
  matchCount: number;
  createdAt: string;
}

export interface SessionSummary {
  projectFingerprint: string;
  projectName: string;
  meta: SessionMeta;
  turnCount: number;
  artifactCount: number;
  mergeCount: number;
  lastTurnAt: string | null;
  sessionId?: string;
  originDeviceId?: string | null;
  headCount?: number;
  heads?: SessionHeadSummary[];
  dlpRedactionsCount?: number;
  hasUnhydratedMirror?: boolean;
}

export type LiveSyncState = "synced" | "modified" | "untracked";

export interface RawHarnessSessionSummary {
  harness: HarnessType;
  conversationId: string;
  title: string;
  projectPath: string | null;
  workspacePaths: string[];
  updatedAt: string;
  stepCount?: number;
  status?: string;
  harnessProjectId?: string | null;
  parentConversationId?: string | null;
  hasTranscript: boolean;
  hasNativeStore?: boolean;
}

export interface LiveSessionStatus {
  summary: RawHarnessSessionSummary;
  projectFingerprint: string;
  projectName: string;
  syncState: LiveSyncState;
  trackedSlug: string | null;
  trackedTurnCount: number;
  trackedUpdatedAt: string | null;
}

export interface ListSessionsResult {
  projects: ProjectSummary[];
  sessions: SessionSummary[];
  liveSessions: LiveSessionStatus[];
  untrackedLiveSessions: LiveSessionStatus[];
}

export interface Turn {
  schemaVersion?: number;
  id: string;
  sequence: number;
  stepIndex?: number | null;
  role: "user" | "assistant" | "system" | "tool";
  type?: "message" | "tool_call" | "tool_result" | "checkpoint" | "system_event";
  sourceHarness: HarnessType;
  sourceDevice: string;
  createdAt: string;
  model?: string | null;
  status?: "completed" | "error" | "cancelled" | "in_progress";
  content: string;
  thinking?: string | null;
}

export interface MergeConflictResolution {
  topic: string;
  resolution: string;
  chosenSide?: "ours" | "theirs" | "synthesized";
}

export interface MergeRecord {
  schemaVersion?: number;
  id: string;
  mergedAt: string;
  baseCommit: string;
  oursBranch: string;
  oursCommit: string;
  theirsBranch: string;
  theirsCommit: string;
  strategy: "structural" | "semantic-llm" | string;
  llmProvider?: string | null;
  conflictsResolved: MergeConflictResolution[];
  summary: string;
}

export interface SessionArtifactEntry {
  relativeName: string;
  isBlobPointer: boolean;
  sizeBytes: number;
  artifactKind?: string;
  hydrated?: boolean;
  dlpStatus?: string;
  isNativeMirror?: boolean;
  dlpRedacted?: boolean;
}

export interface SessionCommitEntry {
  sha: string;
  shortSha: string;
  parents: string[];
  isMerge?: boolean;
  authoredAt: string;
  authorName: string;
  device?: string;
  fromBranch?: string;
  branches?: string[];
  trailers?: Record<string, string>;
  subject: string;
  turnsDelta?: string;
  strategy?: string;
  filesCount?: number;
}

export interface SessionDetail {
  projectFingerprint: string;
  meta: SessionMeta;
  turns: Turn[];
  artifacts: SessionArtifactEntry[];
  context: string;
  merges: MergeRecord[];
  commits?: SessionCommitEntry[];
  sessionId?: string;
  activeHeadId?: string;
  heads?: SessionHeadSummary[];
  dlpAuditEvents?: DlpAuditEvent[];
}

export interface HydrateHeadResult {
  sessionId: string;
  headId: string;
  chunksDownloaded: number;
  bytesDownloaded: number;
  hydrated: boolean;
}

export interface SynthesizeHeadsResult {
  sessionId: string;
  newHeadId: string;
  turnHash: string;
  snapshotHash: string;
}

export interface SearchSessionHit {
  sessionId: string;
  projectFingerprint: string;
  title: string;
  displaySlug: string;
  snippet: string;
}

export interface SearchTurnHit {
  turnHash: string;
  sessionId: string;
  role: string;
  snippet: string;
  createdAt: string;
}

export interface SearchSessionsResult {
  query: string;
  durationMs: number;
  sessionHits: SearchSessionHit[];
  turnHits: SearchTurnHit[];
}

export interface V1MigrationReport {
  projectsMigrated: number;
  sessionsMigrated: number;
  headsMigrated: number;
  turnsMigrated: number;
  artifactsMigrated: number;
  missingBlobsCount: number;
  v1Untouched: boolean;
  migratedAt: string;
}

export interface V1MigrationStatus {
  v1RepoExists: boolean;
  v1HomePath: string;
  v2HomePath: string;
  migrated: boolean;
  report?: V1MigrationReport | null;
}

export interface ExportGitLayoutResult {
  outDir: string;
  projectsExported: number;
  sessionsExported: number;
  headsExported: number;
  turnsExported: number;
  artifactsExported: number;
  skippedUnhydrated: number;
}

export interface CompactRemoteResult {
  dryRun: boolean;
  epochId?: string | null;
  walSegmentsCompacted: number;
  eventsCompacted: number;
  bytesWritten: number;
}

export interface GcRemoteResult {
  dryRun: boolean;
  walsDeleted: number;
  chunksDeleted: number;
  bytesReclaimed: number;
  skippedWithinGrace: number;
}

export interface LocalCoalesceResult {
  dryRun: boolean;
  snapshotsRemoved: number;
  identicalSnapshotsRemoved: number;
  outboxEventsPruned: number;
  orphanPacksRemoved: number;
  orphanChunksRemoved: number;
  bytesReclaimed: number;
}

export interface SnapshotResult {
  committed: boolean;
  reason?: string;
  sha: string | null;
  shortSha: string | null;
  branch: string | null;
  message: string;
  filesCommitted: number;
  ingestion: {
    created: number;
    updated: number;
    unchanged: number;
    totalTurnsAdded: number;
    totalArtifactsWritten: number;
    artifactsSkipped: number;
  } | null;
}

export interface BranchInfo {
  name: string;
  commitSha?: string;
  isCurrent?: boolean;
}

export interface CheckoutResult {
  kind: "session_restored" | "branch_switched";
  restore?: {
    harness: string;
    mode: string;
    launchCommand?: string;
    instructions?: string;
    handoffPath?: string;
    restoredFiles?: string[];
  };
  branch?: BranchInfo;
}

export interface LocalBranchRef {
  name: string;
  isCurrent: boolean;
  commitSha: string;
  shortSha: string;
  subject: string;
  committedAt: string;
  isDeviceBranch: boolean;
  upstream?: string;
  ahead?: number;
  behind?: number;
}

export interface RemoteBranchRef {
  remote: string;
  name: string;
  fullName: string;
  commitSha: string;
  shortSha: string;
  subject: string;
  committedAt: string;
  isDeviceBranch: boolean;
}

export interface CheckpointRef {
  name: string;
  tagName: string;
  commitSha: string;
  shortSha: string;
  subject: string;
  createdAt: string;
}

export interface GitRefsResult {
  headBranch: string | null;
  headCommit: string | null;
  isClean: boolean;
  localBranches: LocalBranchRef[];
  remoteBranches: RemoteBranchRef[];
  checkpoints: CheckpointRef[];
}

export interface GitLogEntry {
  sha: string;
  shortSha: string;
  parents: string[];
  refs: string[];
  branches: string[];
  checkpoints: string[];
  authorName: string;
  authorEmail: string;
  authoredAt: string;
  subject: string;
  body: string;
  trailers: Record<string, string>;
  projectsTouched: string[];
  sessionsTouched: string[];
  filesCount: number;
  insertions: number;
  deletions: number;
}

export interface GitLogResult {
  entries: GitLogEntry[];
  hasMore: boolean;
}

export interface GitCommitFileChange {
  status: "A" | "M" | "D" | "R" | "C" | "T" | "U";
  path: string;
  oldPath?: string;
  insertions: number;
  deletions: number;
  binary: boolean;
}

export type ChangeKind = "added" | "modified" | "deleted";

export interface TurnDiffEntry {
  kind: ChangeKind;
  projectFingerprint: string;
  sessionSlug: string;
  filename: string;
  path: string;
  before: Turn | null;
  after: Turn | null;
  contentPreview: string;
}

export interface ArtifactDiffEntry {
  kind: ChangeKind;
  projectFingerprint: string;
  sessionSlug: string;
  artifactName: string;
  path: string;
  isBlobPointer: boolean;
  beforeSizeBytes: number | null;
  afterSizeBytes: number | null;
  rawDiff?: string;
}

export interface SessionMetaFieldChange {
  field: string;
  before: unknown;
  after: unknown;
}

export interface SessionDiffEntry {
  projectFingerprint: string;
  sessionSlug: string;
  kind: ChangeKind;
  title: string;
  metaBefore: SessionMeta | null;
  metaAfter: SessionMeta | null;
  metaChanges: SessionMetaFieldChange[];
  turns: TurnDiffEntry[];
  artifacts: ArtifactDiffEntry[];
  contextChanged: boolean;
  contextDiff: string | null;
  mergesAdded: MergeRecord[];
}

export interface ProjectDiffEntry {
  fingerprint: string;
  kind: ChangeKind;
  metaBefore: ProjectMeta | null;
  metaAfter: ProjectMeta | null;
  sessions: SessionDiffEntry[];
}

export interface SemanticDiffResult {
  refA: string;
  refB: string;
  mergeBase: string | null;
  hasChanges: boolean;
  totalFilesChanged: number;
  projects: ProjectDiffEntry[];
  otherFiles: Array<{ status: string; path: string; oldPath?: string }>;
  rawDiff: string;
}

export interface GitCommitDetail {
  commit: GitLogEntry;
  files: GitCommitFileChange[];
  rawDiff: string;
  semanticDiff: SemanticDiffResult | null;
}

export interface CheckpointResult {
  name?: string;
  tagName?: string;
  commitSha?: string;
  message?: string;
}

export type ReconcileResolutionKind =
  | "repo_config"
  | "project_meta"
  | "session_meta"
  | "session_context"
  | "session_artifact"
  | "session_turn"
  | "other";

export interface ReconcileFileResolution {
  path: string;
  kind: ReconcileResolutionKind;
  chosenSide: "ours" | "theirs" | "synthesized";
  detail: string;
  sessionKey?: string;
  removedOppositePath?: string;
}

export interface ReconcileBranchesResult {
  status: string;
  merged: boolean;
  skippedDirty?: boolean;
  conflictsDetected?: number;
  conflictsResolved?: number;
  resolutions?: ReconcileFileResolution[];
  sessionsTouched?: string[];
  mergeCommit?: string | null;
  message?: string;
}

export interface StorageSyncResult {
  remote?: string;
  branch?: string;
  updated?: boolean;
  pushed?: boolean;
  pulled?: boolean;
  diverged?: boolean;
  deviceBranchCreated?: string;
  message?: string;
  eventsPulled?: number;
  eventsPushed?: number;
  pulledSessions?: number;
  pulledTurns?: number;
  turnsIndexed?: number;
  snapshotsIndexed?: number;
  pushedSessions?: number;
}

export interface BidirectionalSyncResult {
  remote?: string;
  branch?: string;
  pulled?: boolean;
  pushed?: boolean;
  diverged?: boolean;
  alreadyInProgress?: boolean;
  message?: string;
  localSnapshot?: unknown;
  eventsPulled?: number;
  eventsPushed?: number;
  pulledSessions?: number;
  pulledTurns?: number;
  turnsIndexed?: number;
  snapshotsIndexed?: number;
  pushedSessions?: number;
}

export type GitSyncResult = BidirectionalSyncResult;

export interface ConfiguredRemote {
  name: string;
  url: string;
  kind: RemoteKind;
  providerHint: RemoteProvider;
  endpoint?: string;
  region?: string;
  accountId?: string;
  hydrationMode?: HydrationMode;
  encTier?: EncTier;
  quota?: RemoteQuotaPolicy;
  hasStoredCredentials: boolean;
  hasEncryptionPassphrase: boolean;
  isDefault: boolean;
  updatedAt: string;
}

export interface RemotesListResult {
  defaultRemote: string | null;
  remotes: ConfiguredRemote[];
}

export interface UpsertRemoteRequest {
  name: string;
  mode: "add" | "edit";
  provider: RemoteProvider;
  url: string;
  setAsDefault?: boolean;
  endpoint?: string;
  region?: string;
  accountId?: string;
  accessKeyId?: string;
  secretAccessKey?: string;
  sessionToken?: string;
  username?: string;
  password?: string;
  bearerToken?: string;
  clientId?: string;
  clientSecret?: string;
  refreshToken?: string;
  accessToken?: string;
  accountEmail?: string;
  rootFolderId?: string;
  encryptionPassphrase?: string;
  clearEncryption?: boolean;
  hydrationMode?: HydrationMode;
  encTier?: EncTier;
  initLocalBareRepo?: boolean;
  quota?: RemoteQuotaPolicy;
}

export type UpsertRemoteInput = UpsertRemoteRequest;

export interface VerifyRemoteResult {
  remote: string;
  kind: string;
  url: string;
  ok: boolean;
  message?: string;
}

export interface ClearRemoteCredentialsResult {
  remote: string;
  removedCredentials: boolean;
  removedPassphrase: boolean;
}

export interface MountCloudflareResult {
  bucket: string;
  bucketCreated: boolean;
  authenticatedViaBrowser: boolean;
  remote: ConfiguredRemote;
}

export interface MountGoogleDriveOauthInput {
  remoteName?: string;
  folder?: string;
  appData?: boolean;
  clientId?: string;
  clientSecret?: string;
  relogin?: boolean;
  passphrase?: string;
  applyFreeTierCap?: boolean;
}

export interface MountGoogleDriveOauthResponse {
  remote: ConfiguredRemote;
  folder: string;
  accountEmail?: string;
  authenticatedViaBrowser: boolean;
  message: string;
}

export interface ToolAvailability {
  git?: boolean;
  humaCli?: boolean;
  humaCliPath?: string | null;
  wrangler?: boolean;
  rclone: boolean;
  gdriveOauthReady?: boolean;
}

export type UpdatePhase =
  | "idle"
  | "checking"
  | "upToDate"
  | "available"
  | "downloading"
  | "reconnecting"
  | "verifying"
  | "unpacking"
  | "readyToRestart"
  | "error";

export interface ChangelogBullet {
  text: string;
  version: string;
}

export interface AggregatedChangelogSection {
  title: string;
  items: ChangelogBullet[];
}

export interface RecentReleaseEntry {
  version: string;
  tag: string;
  date?: string;
  notes?: string;
  notesByLocale?: Partial<Record<Locale, string>>;
}

export interface DesktopUpdateState {
  phase: UpdatePhase;
  currentVersion: string;
  latestVersion?: string;
  tagName?: string;
  releaseUrl?: string;
  publishedAt?: string;
  localizedNotes?: string;
  assetSizeBytes?: number;
  bytesDownloaded?: number;
  totalBytes?: number;
  bytesPerSecond?: number;
  lastCheckedAt?: string;
  snoozedUntil?: string | null;
  skippedVersion?: string | null;
  canSelfUpdate: boolean;
  stuckReason?: string;
  error?: string;
  // Multi-version aggregation fields provided by desktop-backend (#155)
  stackedCount?: number;
  firstNewVersion?: string;
  aggregatedSections?: AggregatedChangelogSection[];
  recentReleases?: RecentReleaseEntry[];
}

export interface GitOperationStatusEvent {
  op: "snapshot" | "pull" | "push" | "sync" | "merge" | "checkout";
  running: boolean;
  message?: string;
}

export interface NavNavigateEvent {
  view?: NavView | string;
  tab?: string;
  harness?: HarnessType | "all" | null;
  openUpdateModal?: boolean;
}

export interface ActivityHeatmapDay {
  date: string; // "YYYY-MM-DD"
  sessions: number;
  turns: number;
  bytes: number;
}

export interface ActivityHeatmapReport {
  harness: string | null;
  days: ActivityHeatmapDay[];
  todaySessions: number;
  todayTurns: number;
  last30dSessions: number;
  last30dTurns: number;
  totalSessions: number;
  totalTurns: number;
  activeDays30d: number;
  peakDailyTurns: number;
}

export interface TailscaleSettings {
  enabled: boolean;
  autoConnect: boolean;
  autoSync: boolean;
  allowPeerInbound: boolean;
  tunnelPrivateRemotes: boolean;
  hostname: string;
  controlUrl: string;
  meshPort: number;
}

export interface TailscaleConnectRequest {
  hostname?: string;
  controlUrl?: string;
  authKey?: string;
  saveAuthKey?: boolean;
  allowPeerInbound?: boolean;
  tunnelPrivateRemotes?: boolean;
  openBrowser?: boolean;
}

export interface TailscaleSettingsPatch {
  autoConnect?: boolean;
  autoSync?: boolean;
  allowPeerInbound?: boolean;
  tunnelPrivateRemotes?: boolean;
  hostname?: string;
  controlUrl?: string;
  authKey?: string;
  clearAuthKey?: boolean;
}

export interface TailscaleSelfNode {
  id: string;
  hostname: string;
  dnsName: string;
  tailscaleIps: string[];
  online: boolean;
  tailnetName?: string | null;
  loginName?: string | null;
  displayName?: string | null;
  userId: number;
}

export interface TailscalePeerNode {
  id: string;
  hostname: string;
  dnsName: string;
  tailscaleIps: string[];
  online: boolean;
  sameUser: boolean;
  os?: string | null;
  curAddr?: string | null;
  relay?: string | null;
  connectionKind: "direct" | "relay" | "offline" | string;
  lastSeen?: string | null;
  isHumaPeer: boolean;
  humaDeviceId?: string | null;
  humaDeviceName?: string | null;
  humaVersion?: string | null;
  humaSessionCount?: number | null;
  humaHeadCount?: number | null;
  humaLatestHlc?: string | null;
  latencyMs?: number | null;
  probeError?: string | null;
  lastSyncedAt?: string | null;
  syncing: boolean;
}

export interface TailscaleStatusReport {
  sidecarAvailable: boolean;
  sidecarPath?: string | null;
  backendState: "Stopped" | "Starting" | "NeedsLogin" | "NeedsMachineAuth" | "Running" | "Error" | string;
  authUrl?: string | null;
  lastError?: string | null;
  settings: TailscaleSettings;
  hasSavedAuthKey: boolean;
  health: string[];
  selfNode?: TailscaleSelfNode | null;
  peers: TailscalePeerNode[];
  lastSyncAt?: string | null;
  syncingPeerId?: string | null;
}

export interface TailscalePeerSyncProgress {
  peerId: string;
  peerName: string;
  stage: "fetching-delta" | "downloading-cas" | "applying" | "nudging" | string;
  completedObjects: number;
  totalObjects: number;
  downloadedBytes: number;
  pulledEvents: number;
  pulledSessions: number;
  pulledTurns: number;
}

export interface TailscalePeerSyncReport {
  peerId: string;
  peerName: string;
  peerDeviceId: string;
  pulledEvents: number;
  pulledSessions: number;
  pulledTurns: number;
  downloadedPacks: number;
  downloadedChunks: number;
  downloadedBytes: number;
  nudgedPeer: boolean;
  serverLatestHlc?: string | null;
}

export interface TailscaleSyncPeersResult {
  syncedPeers: number;
  totalPulledEvents: number;
  totalPulledSessions: number;
  totalPulledTurns: number;
  totalDownloadedBytes: number;
  reports: TailscalePeerSyncReport[];
  errors: string[];
}
