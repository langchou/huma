import { z } from "zod";

export const HUMA_SCHEMA_VERSION = 1 as const;

export const HarnessTypeSchema = z.enum([
  "antigravity",
  "claude-code",
  "codex",
  "gemini-cli",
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

export const HostCatalogSessionSchema = z.object({
  projectFingerprint: z.string().min(1),
  projectName: z.string().min(1),
  slug: z.string().min(1),
  title: z.string().min(1),
  sourceHarness: HarnessTypeSchema,
  sourceDevice: z.string().min(1),
  codeBranch: z.string().nullable().default(null),
  codeCommitSha: z.string().nullable().default(null),
  turnCount: z.number().int().nonnegative(),
  artifactCount: z.number().int().nonnegative(),
  tags: z.array(z.string()).default([]),
  createdAt: z.string().datetime(),
  updatedAt: z.string().datetime(),
});
export type HostCatalogSession = z.infer<typeof HostCatalogSessionSchema>;

export const HostCatalogProjectSchema = z.object({
  fingerprint: z.string().min(1),
  name: z.string().min(1),
  kind: z.enum(["git", "directory", "global"]).default("git"),
  gitRemoteUrl: z.string().nullable().default(null),
  harnesses: z.array(HarnessTypeSchema).default([]),
  sessionCount: z.number().int().nonnegative(),
  updatedAt: z.string().datetime(),
});
export type HostCatalogProject = z.infer<typeof HostCatalogProjectSchema>;

export const HostCatalogBranchSchema = z.object({
  name: z.string().min(1),
  commitSha: z.string().min(1),
  shortSha: z.string().min(1),
  subject: z.string(),
  committedAt: z.string(),
  isDeviceBranch: z.boolean().default(false),
});
export type HostCatalogBranch = z.infer<typeof HostCatalogBranchSchema>;

export const HostCatalogCheckpointSchema = z.object({
  name: z.string().min(1),
  commitSha: z.string().min(1),
  shortSha: z.string().min(1),
  subject: z.string(),
  createdAt: z.string(),
});
export type HostCatalogCheckpoint = z.infer<typeof HostCatalogCheckpointSchema>;

export const HostCatalogSchema = z.object({
  schemaVersion: z.literal(HUMA_SCHEMA_VERSION).default(HUMA_SCHEMA_VERSION),
  updatedAt: z.string().datetime(),
  updatedByDevice: z.string().min(1),
  branch: z.string().min(1),
  headCommit: z.string().nullable().default(null),
  projects: z.array(HostCatalogProjectSchema).default([]),
  sessions: z.array(HostCatalogSessionSchema).default([]),
  branches: z.array(HostCatalogBranchSchema).default([]),
  checkpoints: z.array(HostCatalogCheckpointSchema).default([]),
});
export type HostCatalog = z.infer<typeof HostCatalogSchema>;

export const HostSessionArtifactInfoSchema = z.object({
  relativeName: z.string().min(1),
  sizeBytes: z.number().int().nonnegative(),
  isBlobPointer: z.boolean().default(false),
  sha256: z.string().optional(),
  mimeType: z.string().nullable().optional(),
  inlinePreview: z.string().nullable().optional(),
});
export type HostSessionArtifactInfo = z.infer<typeof HostSessionArtifactInfoSchema>;

export const HostSessionDocumentSchema = z.object({
  schemaVersion: z.literal(HUMA_SCHEMA_VERSION).default(HUMA_SCHEMA_VERSION),
  projectFingerprint: z.string().min(1),
  projectName: z.string().min(1),
  meta: SessionMetaSchema,
  turns: z.array(TurnSchema).default([]),
  artifacts: z.array(HostSessionArtifactInfoSchema).default([]),
  contextMarkdown: z.string().default(""),
  merges: z.array(MergeRecordSchema).default([]),
});
export type HostSessionDocument = z.infer<typeof HostSessionDocumentSchema>;
