import type { MergeConflictResolution, ProjectMeta, Turn } from "@sgit/core";

export type LlmProviderId = "gemini" | "anthropic" | "openai" | "ollama";

export interface SemanticMergeInput {
  project: ProjectMeta;
  sessionSlug: string;
  baseCommit: string;
  oursBranch: string;
  theirsBranch: string;
  baseTurns: Turn[];
  oursTurns: Turn[];
  theirsTurns: Turn[];
  baseContext: string;
  oursContext: string;
  theirsContext: string;
}

export interface SemanticMergeOutput {
  mergedContextMarkdown: string;
  summary: string;
  conflictsResolved: MergeConflictResolution[];
  provider: LlmProviderId;
  model: string;
}

export interface LlmProvider {
  readonly id: LlmProviderId;
  readonly displayName: string;
  mergeSessions(input: SemanticMergeInput): Promise<SemanticMergeOutput>;
}
