import type {
  AppendTurnInput,
  HandoffBundleResult,
  HarnessConfigEntry,
  HarnessType,
  HistoricalSessionSnapshot,
  SessionMeta,
  HumaPaths,
} from "@huma/core";

export interface HarnessDetectionResult {
  harness: HarnessType;
  displayName: string;
  detected: boolean;
  dataDir: string | null;
  details?: string;
}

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
  /** True when a native `.db`/`.pb` conversation store exists on disk even without a JSONL transcript. */
  hasNativeStore?: boolean;
}

export interface ExportedArtifact {
  relativeName: string;
  content: Uint8Array;
  mimeType?: string;
  summary?: string;
}

export interface ExportedHarnessSession {
  meta: Omit<SessionMeta, "schemaVersion" | "id" | "slug" | "sourceDevice">;
  projectPath: string | null;
  turns: AppendTurnInput[];
  artifacts: ExportedArtifact[];
  contextMarkdown?: string;
}

export interface ListSessionsFilter {
  projectPath?: string | null;
  includeSubagents?: boolean;
  limit?: number;
}

export interface ExportSessionOptions {
  includeToolResults?: boolean;
  includeSystemMessages?: boolean;
}

export interface RestoreSessionOptions {
  paths: HumaPaths;
  targetProjectPath?: string | null;
  mode?: "auto" | "native" | "conversation-service" | "handoff" | "agy-cli";
  model?: string;
  projectId?: string;
  outDir?: string;
  dryRun?: boolean;
  noPrompt?: boolean;
  force?: boolean;
}

export interface RestoreSessionResult {
  harness: HarnessType | "handoff";
  mode: "native" | "conversation-service" | "handoff" | "agy-cli";
  conversationId?: string;
  nativePath?: string;
  backupPath?: string;
  handoffBundle: HandoffBundleResult;
  launchCommand?: string;
  instructions: string;
  warnings?: string[];
  apiResponse?: unknown;
}

export interface HarnessAdapter {
  readonly id: HarnessType;
  readonly displayName: string;
  detect(): Promise<HarnessDetectionResult>;
  listSessions?(filter?: ListSessionsFilter): Promise<RawHarnessSessionSummary[]>;
  exportSession?(
    conversationId: string,
    options?: ExportSessionOptions,
  ): Promise<ExportedHarnessSession>;
  restoreSession?(
    snapshot: HistoricalSessionSnapshot,
    options: RestoreSessionOptions,
  ): Promise<RestoreSessionResult>;
}

export function detectionToConfigEntry(result: HarnessDetectionResult): HarnessConfigEntry {
  return {
    detected: result.detected,
    enabled: result.detected,
    dataDir: result.dataDir,
    detectedAt: new Date().toISOString(),
  };
}
