import { homedir } from "node:os";
import { join } from "node:path";
import {
  type HistoricalSessionSnapshot,
  materializeHandoffBundle,
} from "@huma/core";
import type { RestoreSessionOptions, RestoreSessionResult } from "../types.ts";
import { restoreAntigravityNativeMirror } from "./native-mirror.ts";

export interface ConversationServiceConfig {
  lsAddress: string;
  csrfToken: string;
  defaultProjectId?: string;
}

export interface CreateConversationRequest {
  title?: string;
  projectId?: string;
  environmentId?: string;
  model?: string;
  tags?: string[];
  prompt?: Array<{ text: string }>;
}

export interface CreateConversationResponse {
  conversation?: {
    id?: string;
    metadata?: Record<string, unknown>;
    annotations?: Record<string, unknown>;
    state?: Record<string, unknown>;
  };
}

export function detectConversationServiceEnv(
  env: Record<string, string | undefined> = process.env,
): ConversationServiceConfig | null {
  const lsAddress = env.ANTIGRAVITY_LS_ADDRESS?.trim();
  const csrfToken = env.ANTIGRAVITY_CSRF_TOKEN?.trim();
  if (!lsAddress || !csrfToken) {
    return null;
  }
  const projectId = env.ANTIGRAVITY_PROJECT_ID?.trim();
  return {
    lsAddress,
    csrfToken,
    defaultProjectId: projectId && projectId.length > 0 ? projectId : undefined,
  };
}

export async function createAntigravityConversation(
  config: ConversationServiceConfig,
  payload: CreateConversationRequest,
  fetchImpl: typeof fetch = fetch,
): Promise<CreateConversationResponse> {
  const url = `http://${config.lsAddress}/product.v1.ConversationService/CreateConversation`;
  const response = await fetchImpl(url, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "Connect-Protocol-Version": "1",
      "x-antigravity-csrf-token": config.csrfToken,
    },
    body: JSON.stringify(payload),
  });

  const text = await response.text();
  if (!response.ok) {
    throw new Error(
      `Antigravity ConversationService/CreateConversation failed (HTTP ${response.status}): ${text}`,
    );
  }

  try {
    return JSON.parse(text) as CreateConversationResponse;
  } catch {
    throw new Error(`Invalid JSON from ConversationService/CreateConversation: ${text}`);
  }
}

export function buildAgyLaunchCommand(handoffPath: string, targetProjectPath?: string | null): string {
  const quotedPath = JSON.stringify(handoffPath);
  const promptArg = `$(cat ${quotedPath})`;
  if (targetProjectPath) {
    return `cd ${JSON.stringify(targetProjectPath)} && agy -i "${promptArg}"`;
  }
  return `agy -i "${promptArg}"`;
}

export async function restoreToAntigravity(
  snapshot: HistoricalSessionSnapshot,
  options: RestoreSessionOptions,
  deps?: {
    antigravityDir?: string;
    env?: Record<string, string | undefined>;
    fetchImpl?: typeof fetch;
  },
): Promise<RestoreSessionResult> {
  const requestedMode = options.mode ?? "auto";

  if (requestedMode === "native") {
    const antigravityDir = deps?.antigravityDir ?? join(homedir(), ".gemini", "antigravity");
    return restoreAntigravityNativeMirror(antigravityDir, snapshot, options);
  }

  const handoffBundle = materializeHandoffBundle(options.paths, snapshot, {
    outDir: options.outDir,
    targetHarness: "antigravity",
  });

  const envConfig = detectConversationServiceEnv(deps?.env);
  const launchCommand = buildAgyLaunchCommand(handoffBundle.handoffPath, options.targetProjectPath);

  if (requestedMode === "handoff" || options.dryRun) {
    return {
      harness: "antigravity",
      mode: "handoff",
      handoffBundle,
      launchCommand,
      instructions: [
        `Materialized handoff bundle at: ${handoffBundle.handoffPath}`,
        `Resume in Antigravity CLI with: ${launchCommand}`,
      ].join("\n"),
    };
  }

  if (requestedMode === "agy-cli") {
    return {
      harness: "antigravity",
      mode: "agy-cli",
      handoffBundle,
      launchCommand,
      instructions: [
        `Handoff bundle ready at: ${handoffBundle.handoffPath}`,
        `Run to continue interactively in Antigravity CLI:`,
        `  ${launchCommand}`,
      ].join("\n"),
    };
  }

  if (requestedMode === "conversation-service" && !envConfig) {
    throw new Error(
      "ConversationService mode requires ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN environment variables (available inside an Antigravity shell). Use --handoff-only or agy CLI instead.",
    );
  }

  if (envConfig) {
    const metadataProjectId =
      typeof snapshot.meta.metadata?.antigravityProjectId === "string" &&
      snapshot.meta.metadata.antigravityProjectId !== "outside-of-project"
        ? snapshot.meta.metadata.antigravityProjectId
        : undefined;

    const projectId = options.projectId ?? envConfig.defaultProjectId ?? metadataProjectId;
    const tags = Array.from(new Set(["huma", "huma-restored", ...snapshot.meta.tags]));

    const payload: CreateConversationRequest = {
      title: `[huma] ${snapshot.meta.title}`,
      model: options.model ?? "pro",
      tags,
      ...(projectId ? { projectId } : {}),
      ...(options.noPrompt ? {} : { prompt: [{ text: handoffBundle.promptText }] }),
    };

    const apiResponse = await createAntigravityConversation(
      envConfig,
      payload,
      deps?.fetchImpl ?? fetch,
    );
    const conversationId = apiResponse.conversation?.id;

    return {
      harness: "antigravity",
      mode: "conversation-service",
      conversationId,
      handoffBundle,
      launchCommand,
      apiResponse,
      instructions: conversationId
        ? `Created Antigravity conversation ${conversationId} via ConversationService.\nHandoff bundle saved at: ${handoffBundle.handoffPath}`
        : `Submitted restore request to ConversationService.\nHandoff bundle saved at: ${handoffBundle.handoffPath}`,
    };
  }

  // Auto fallback when running outside an Antigravity LS shell
  return {
    harness: "antigravity",
    mode: "handoff",
    handoffBundle,
    launchCommand,
    instructions: [
      `ANTIGRAVITY_LS_ADDRESS not present in current shell; generated portable Handoff bundle instead.`,
      `  Handoff: ${handoffBundle.handoffPath}`,
      `  Resume via CLI: ${launchCommand}`,
    ].join("\n"),
  };
}
