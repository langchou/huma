import YAML from "yaml";
import { z } from "zod";
import { sanitizeDeviceId, sha256Hex } from "../utils/hash.ts";
import { DEFAULT_BLOB_THRESHOLD_BYTES, HUMA_SCHEMA_VERSION } from "../utils/paths.ts";

export const HarnessTypeSchema = z.enum([
  "antigravity",
  "agy-cli",
  "claude-code",
  "claude-desktop",
  "codex",
  "gemini-cli",
  "kimi",
  "zcode",
  "pi",
  "pi-desktop",
  "omp",
  "stepcode",
  "raft",
  "cindy",
  "workbuddy",
  "workbuddy-ai",
  "codebuddy",
  "opencode",
  "cursor",
  "cline",
  "droid",
  "grok",
  "qoder",
  "qoder-cn",
  "dsh",
  "hermes",
  "devin",
  "minimax-code",
  "dim",
  "liveagent",
  "alma",
  "openmausbot",
  "catpaw",
  "manual",
]);
export type HarnessType = z.infer<typeof HarnessTypeSchema>;

export const TurnRoleSchema = z.enum(["user", "assistant", "system", "tool"]);
export type TurnRole = z.infer<typeof TurnRoleSchema>;

export const TurnTypeSchema = z.enum([
  "message",
  "tool_call",
  "tool_result",
  "checkpoint",
  "system_event",
]);
export type TurnType = z.infer<typeof TurnTypeSchema>;

export const TurnStatusSchema = z.enum(["completed", "error", "cancelled", "in_progress"]);
export type TurnStatus = z.infer<typeof TurnStatusSchema>;

export const ToolCallSchema = z.object({
  id: z.string().optional(),
  name: z.string().min(1),
  arguments: z.unknown().optional(),
  output: z.unknown().optional(),
  error: z.string().nullable().optional(),
});
export type ToolCall = z.infer<typeof ToolCallSchema>;

export const TokenUsageSchema = z.object({
  inputTokens: z.number().int().nonnegative().optional(),
  outputTokens: z.number().int().nonnegative().optional(),
  cacheReadTokens: z.number().int().nonnegative().optional(),
  totalTokens: z.number().int().nonnegative().optional(),
});
export type TokenUsage = z.infer<typeof TokenUsageSchema>;

export const TurnSchema = z.object({
  schemaVersion: z.literal(HUMA_SCHEMA_VERSION).default(HUMA_SCHEMA_VERSION),
  id: z.string().min(6),
  sequence: z.number().int().nonnegative(),
  stepIndex: z.number().int().nonnegative().nullable().default(null),
  role: TurnRoleSchema,
  type: TurnTypeSchema.default("message"),
  sourceHarness: HarnessTypeSchema,
  sourceDevice: z.string().min(1),
  createdAt: z.string().datetime(),
  model: z.string().nullable().default(null),
  status: TurnStatusSchema.default("completed"),
  content: z.string(),
  thinking: z.string().nullable().default(null),
  toolCalls: z.array(ToolCallSchema).optional(),
  usage: TokenUsageSchema.optional(),
  parentTurnId: z.string().nullable().default(null),
  metadata: z.record(z.unknown()).optional(),
});
export type Turn = z.infer<typeof TurnSchema>;

export const MergeConflictResolutionSchema = z.object({
  topic: z.string().min(1),
  resolution: z.string().min(1),
  chosenSide: z.enum(["ours", "theirs", "synthesized"]).optional(),
});
export type MergeConflictResolution = z.infer<typeof MergeConflictResolutionSchema>;

export const MergeRecordSchema = z.object({
  schemaVersion: z.literal(HUMA_SCHEMA_VERSION).default(HUMA_SCHEMA_VERSION),
  id: z.string().min(1),
  mergedAt: z.string().datetime(),
  baseCommit: z.string().min(1),
  oursBranch: z.string().min(1),
  oursCommit: z.string().min(1),
  theirsBranch: z.string().min(1),
  theirsCommit: z.string().min(1),
  strategy: z.enum(["structural", "semantic-llm"]),
  llmProvider: z.string().nullable().default(null),
  conflictsResolved: z.array(MergeConflictResolutionSchema).default([]),
  summary: z.string(),
});
export type MergeRecord = z.infer<typeof MergeRecordSchema>;

export const SessionMetaSchema = z.object({
  schemaVersion: z.literal(HUMA_SCHEMA_VERSION).default(HUMA_SCHEMA_VERSION),
  id: z.string().min(1),
  slug: z.string().min(1),
  title: z.string().min(1),
  sourceHarness: HarnessTypeSchema,
  sourceConversationId: z.string().nullable().default(null),
  sourceDevice: z.string().min(1),
  codeCommitSha: z.string().nullable().default(null),
  codeBranch: z.string().nullable().default(null),
  tags: z.array(z.string()).default([]),
  metadata: z.record(z.unknown()).optional(),
  createdAt: z.string().datetime(),
  updatedAt: z.string().datetime(),
});
export type SessionMeta = z.infer<typeof SessionMetaSchema>;

export const BlobPointerSchema = z.object({
  schemaVersion: z.literal(HUMA_SCHEMA_VERSION).default(HUMA_SCHEMA_VERSION),
  type: z.enum(["huma-blob-pointer", "sgit-blob-pointer"]).default("huma-blob-pointer"),
  sha256: z.string().regex(/^[a-f0-9]{64}$/),
  sizeBytes: z.number().int().nonnegative(),
  mimeType: z.string().nullable().default(null),
  originalFilename: z.string().min(1),
  storageKey: z.string().min(1),
});
export type BlobPointer = z.infer<typeof BlobPointerSchema>;

export const ProjectMetaSchema = z.object({
  schemaVersion: z.literal(HUMA_SCHEMA_VERSION).default(HUMA_SCHEMA_VERSION),
  fingerprint: z.string().min(1),
  name: z.string().min(1),
  kind: z.enum(["git", "directory", "global"]).default("git"),
  gitRootCommit: z.string().nullable().default(null),
  gitRemoteUrl: z.string().nullable().default(null),
  harnesses: z.array(HarnessTypeSchema).default([]),
  createdAt: z.string().datetime(),
  updatedAt: z.string().datetime(),
});
export type ProjectMeta = z.infer<typeof ProjectMetaSchema>;

export const RepoConfigSchema = z.object({
  schemaVersion: z.literal(HUMA_SCHEMA_VERSION).default(HUMA_SCHEMA_VERSION),
  blobThresholdBytes: z.number().int().positive().default(DEFAULT_BLOB_THRESHOLD_BYTES),
  createdAt: z.string().datetime(),
});
export type RepoConfig = z.infer<typeof RepoConfigSchema>;

export const HarnessConfigEntrySchema = z.object({
  detected: z.boolean(),
  enabled: z.boolean().default(true),
  dataDir: z.string().nullable().default(null),
  detectedAt: z.string().datetime().optional(),
});
export type HarnessConfigEntry = z.infer<typeof HarnessConfigEntrySchema>;

export const CLOUDFLARE_R2_FREE_STORAGE_BYTES = 10_000_000_000;
export const CLOUDFLARE_R2_SAFE_CAP_BYTES = 9_500_000_000;
export const CLOUDFLARE_R2_FREE_CLASS_A_OPS = 1_000_000;
export const CLOUDFLARE_R2_FREE_CLASS_B_OPS = 10_000_000;

export const GOOGLE_DRIVE_FREE_STORAGE_BYTES = 15_000_000_000;
export const GOOGLE_DRIVE_SAFE_CAP_BYTES = 14_000_000_000;

export const RemoteKindSchema = z.enum(["cf-r2", "gdrive", "git", "rclone", "webdav", "s3"]);
export type RemoteKind = z.infer<typeof RemoteKindSchema>;

export const RemoteRotatePolicySchema = z
  .object({
    compactBundles: z.boolean().default(true),
    keepRecentBundles: z.number().int().min(1).max(50).default(2),
    pruneOrphanBlobs: z.boolean().default(true),
    evictOldestBlobs: z.boolean().default(false),
    maxAgeDays: z.number().int().min(1).max(3650).nullable().optional(),
    targetPercent: z.number().int().min(20).max(95).default(80),
  })
  .passthrough();
export type RemoteRotatePolicy = z.infer<typeof RemoteRotatePolicySchema>;
export type RemoteRotatePolicyInput = z.input<typeof RemoteRotatePolicySchema>;

export const RemoteQuotaPresetSchema = z.enum(["r2-free", "gdrive-free", "custom", "unlimited"]);
export type RemoteQuotaPreset = z.infer<typeof RemoteQuotaPresetSchema>;

export const RemoteQuotaOnExceedSchema = z.enum(["rotate", "block", "warn"]);
export type RemoteQuotaOnExceed = z.infer<typeof RemoteQuotaOnExceedSchema>;

export const RemoteQuotaPolicySchema = z
  .object({
    preset: RemoteQuotaPresetSchema.optional(),
    maxBytes: z.number().int().positive().nullable().optional(),
    warnPercent: z.number().int().min(10).max(99).default(80),
    onExceed: RemoteQuotaOnExceedSchema.default("rotate"),
    rotate: RemoteRotatePolicySchema.optional(),
  })
  .passthrough();
export type RemoteQuotaPolicy = z.infer<typeof RemoteQuotaPolicySchema>;
export type RemoteQuotaPolicyInput = z.input<typeof RemoteQuotaPolicySchema>;

export const RemoteConfigEntrySchema = z.object({
  url: z.string().min(1),
  kind: RemoteKindSchema,
  endpoint: z.string().optional(),
  region: z.string().optional(),
  accountId: z.string().optional(),
  quota: RemoteQuotaPolicySchema.optional(),
  updatedAt: z.string().datetime(),
});
export type RemoteConfigEntry = z.infer<typeof RemoteConfigEntrySchema>;
export const RemoteConfigSchema = RemoteConfigEntrySchema;

export const WebdavCredentialSchema = z.object({
  kind: z.literal("webdav"),
  username: z.string().optional(),
  password: z.string().optional(),
  bearerToken: z.string().optional(),
  encryptionPassphrase: z.string().optional(),
});
export type WebdavCredential = z.infer<typeof WebdavCredentialSchema>;

export const S3CredentialSchema = z.object({
  kind: z.literal("s3"),
  accessKeyId: z.string().min(1),
  secretAccessKey: z.string().min(1),
  sessionToken: z.string().optional(),
  endpoint: z.string().optional(),
  region: z.string().optional(),
  accountId: z.string().optional(),
  encryptionPassphrase: z.string().optional(),
});
export type S3Credential = z.infer<typeof S3CredentialSchema>;

export const GdriveCredentialSchema = z.object({
  kind: z.literal("gdrive"),
  clientId: z.string().min(1).optional(),
  clientSecret: z.string().optional(),
  refreshToken: z.string().min(1).optional(),
  accessToken: z.string().min(1).optional(),
  accessTokenExpiresAt: z.string().datetime().optional(),
  accountEmail: z.string().optional(),
  rootFolderId: z.string().optional(),
  encryptionPassphrase: z.string().optional(),
});
export type GdriveCredential = z.infer<typeof GdriveCredentialSchema>;

export const RemoteCredentialSchema = z.discriminatedUnion("kind", [
  WebdavCredentialSchema,
  S3CredentialSchema,
  GdriveCredentialSchema,
]);
export type RemoteCredential = z.infer<typeof RemoteCredentialSchema>;

export const CredentialsFileSchema = z.object({
  schemaVersion: z.literal(HUMA_SCHEMA_VERSION).default(HUMA_SCHEMA_VERSION),
  remotes: z.record(z.string(), RemoteCredentialSchema).default({}),
  encryption: z.record(z.string(), z.string().min(1)).default({}),
  updatedAt: z.string().datetime(),
});
export type CredentialsFile = z.infer<typeof CredentialsFileSchema>;

export const LocaleSchema = z.enum(["en", "zh-CN"]);
export type HumaLocale = z.infer<typeof LocaleSchema>;

export const ResourceProfileSchema = z.enum(["eco", "balanced", "fast"]).default("balanced");
export type ResourceProfile = z.infer<typeof ResourceProfileSchema>;

export type ResourceOsQos = "background" | "utility" | "normal";

export interface ResourceProfileTuning {
  profile: ResourceProfile;
  startupDelayMs: number;
  pollIntervalMs: number;
  harnessesPerPoll: number;
  maxSessionsPerWave: number;
  yieldBetweenItemsMs: number;
  uploadConcurrency: number;
  uploadPacingMs: number;
  osQos: ResourceOsQos;
}

export function getResourceProfileTuning(
  profile?: ResourceProfile | null,
): ResourceProfileTuning {
  const resolved: ResourceProfile =
    profile === "eco" || profile === "fast" ? profile : "balanced";
  switch (resolved) {
    case "eco":
      return {
        profile: "eco",
        startupDelayMs: 5000,
        pollIntervalMs: 90_000,
        harnessesPerPoll: 1,
        maxSessionsPerWave: 15,
        yieldBetweenItemsMs: 35,
        uploadConcurrency: 1,
        uploadPacingMs: 120,
        osQos: "background",
      };
    case "fast":
      return {
        profile: "fast",
        startupDelayMs: 500,
        pollIntervalMs: 30_000,
        harnessesPerPoll: 99,
        maxSessionsPerWave: 0,
        yieldBetweenItemsMs: 0,
        uploadConcurrency: 4,
        uploadPacingMs: 0,
        osQos: "normal",
      };
    case "balanced":
    default:
      return {
        profile: "balanced",
        startupDelayMs: 3000,
        pollIntervalMs: 60_000,
        harnessesPerPoll: 2,
        maxSessionsPerWave: 25,
        yieldBetweenItemsMs: 15,
        uploadConcurrency: 2,
        uploadPacingMs: 45,
        osQos: "utility",
      };
  }
}

export const HumaUpdateConfigSchema = z
  .object({
    mirror: z.string().nullable().optional(),
    proxy: z.string().nullable().optional(),
    autoCheck: z.boolean().optional(),
    checkIntervalHours: z.number().int().positive().optional(),
    autoDownload: z.boolean().optional(),
    snoozedUntil: z.string().nullable().optional(),
    skippedVersion: z.string().nullable().optional(),
  })
  .passthrough();
export type HumaUpdateConfig = z.infer<typeof HumaUpdateConfigSchema>;

export const HumaConfigSchema = z
  .object({
    schemaVersion: z.literal(HUMA_SCHEMA_VERSION).default(HUMA_SCHEMA_VERSION),
    deviceId: z.string().min(1),
    deviceName: z.string().min(1),
    defaultBranch: z.string().min(1).default("main"),
    autoSync: z.boolean().default(false),
    defaultRemote: z.string().nullable().default(null),
    language: LocaleSchema.optional(),
    update: HumaUpdateConfigSchema.optional(),
    idleSeconds: z.number().int().nonnegative().optional(),
    intervalSeconds: z.number().int().positive().optional(),
    resourceProfile: ResourceProfileSchema.optional(),
    harnesses: z.record(HarnessTypeSchema, HarnessConfigEntrySchema).default({}),
    remotes: z.record(z.string(), RemoteConfigEntrySchema).default({}),
    createdAt: z.string().datetime(),
    updatedAt: z.string().datetime(),
  })
  .passthrough();
export type HumaConfig = z.infer<typeof HumaConfigSchema>;

export const DeviceProjectPathEntrySchema = z.object({
  primaryPath: z.string().min(1),
  paths: z.array(z.string().min(1)).default([]),
  name: z.string().min(1),
  lastAccessedAt: z.string().datetime(),
});
export type DeviceProjectPathEntry = z.infer<typeof DeviceProjectPathEntrySchema>;

export const DevicePathsSchema = z.object({
  schemaVersion: z.literal(HUMA_SCHEMA_VERSION).default(HUMA_SCHEMA_VERSION),
  projects: z.record(z.string(), DeviceProjectPathEntrySchema).default({}),
});
export type DevicePaths = z.infer<typeof DevicePathsSchema>;

export function computeTurnId(input: {
  sequence: number;
  role: TurnRole;
  type?: TurnType;
  sourceHarness: HarnessType;
  sourceDevice: string;
  createdAt: string;
  content: string;
  stepIndex?: number | null;
}): string {
  const payload = JSON.stringify({
    sequence: input.sequence,
    stepIndex: input.stepIndex ?? null,
    role: input.role,
    type: input.type ?? "message",
    sourceHarness: input.sourceHarness,
    sourceDevice: input.sourceDevice,
    createdAt: input.createdAt,
    content: input.content,
  });
  return sha256Hex(payload).slice(0, 16);
}

export function formatTurnFilename(sequence: number, deviceId: string, turnId: string): string {
  const paddedSeq = String(sequence).padStart(4, "0");
  const safeDevice = sanitizeDeviceId(deviceId);
  const shortId = turnId.replace(/[^a-zA-Z0-9]/g, "").slice(0, 6).toLowerCase() || "000000";
  return `${paddedSeq}_${safeDevice}_${shortId}.json`;
}

export interface ParsedTurnFilename {
  sequence: number;
  deviceId: string;
  shortId: string;
}

export function parseTurnFilename(filename: string): ParsedTurnFilename | null {
  const match = /^(\d{4,})_([a-z0-9-]+)_([a-z0-9]{6,})\.json$/i.exec(filename);
  if (!match) {
    return null;
  }
  const seqStr = match[1];
  const deviceId = match[2];
  const shortId = match[3];
  if (!seqStr || !deviceId || !shortId) {
    return null;
  }
  return {
    sequence: Number.parseInt(seqStr, 10),
    deviceId,
    shortId,
  };
}

const nativeBunYamlParse: ((content: string) => unknown) | null =
  typeof Bun !== "undefined" &&
  typeof (Bun as unknown as { YAML?: { parse?: (s: string) => unknown } }).YAML?.parse ===
    "function"
    ? (Bun as unknown as { YAML: { parse: (s: string) => unknown } }).YAML.parse
    : null;

export function parseYamlWithSchema<T extends z.ZodTypeAny>(
  content: string,
  schema: T,
): z.infer<T> {
  if (nativeBunYamlParse) {
    try {
      const fastParsed = nativeBunYamlParse(content);
      const checked = schema.safeParse(fastParsed);
      if (checked.success) {
        return checked.data;
      }
    } catch {
      // Fall through to full YAML 1.2 parser
    }
  }
  const parsed = YAML.parse(content);
  return schema.parse(parsed);
}

export function stringifyYaml(value: unknown): string {
  return YAML.stringify(value, {
    indent: 2,
    lineWidth: 120,
  });
}
