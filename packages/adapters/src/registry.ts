import type { HarnessConfigEntry, HarnessType } from "@huma/core";
import { createAgyCliAdapter } from "./agy-cli/adapter.ts";
import { createAntigravityAdapter } from "./antigravity/adapter.ts";
import { createClaudeCodeAdapter } from "./claude-code/adapter.ts";
import { createCodexAdapter } from "./codex/adapter.ts";
import type { DetectorOptions } from "./detectors.ts";
import { createGeminiCliAdapter } from "./gemini-cli/adapter.ts";
import { createKimiAdapter } from "./kimi/adapter.ts";
import {
  createAlmaAdapter,
  createCatPawAdapter,
  createCindyAdapter,
  createClaudeDesktopAdapter,
  createClineAdapter,
  createCodeBuddyAdapter,
  createCursorAdapter,
  createDevinAdapter,
  createDimAdapter,
  createDroidAdapter,
  createDshAdapter,
  createGrokAdapter,
  createHermesAdapter,
  createLiveAgentAdapter,
  createMiniMaxCodeAdapter,
  createOmpAdapter,
  createOpenCodeAdapter,
  createOpenMausBotAdapter,
  createQoderAdapter,
  createQoderCnAdapter,
  createRaftAdapter,
  createStepCodeAdapter,
  createWorkBuddyAiAdapter,
} from "./magpie/index.ts";
import { createPiAdapter } from "./pi/adapter.ts";
import { createPiDesktopAdapter } from "./pi-desktop/adapter.ts";
import {
  detectionToConfigEntry,
  type HarnessAdapter,
  type HarnessDetectionResult,
} from "./types.ts";
import { createWorkBuddyAdapter } from "./workbuddy/adapter.ts";
import { createZcodeAdapter } from "./zcode/adapter.ts";

export class AdapterRegistry {
  private readonly adapters = new Map<HarnessType, HarnessAdapter>();

  register(adapter: HarnessAdapter): this {
    this.adapters.set(adapter.id, adapter);
    return this;
  }

  get(id: HarnessType): HarnessAdapter | undefined {
    return this.adapters.get(id);
  }

  list(): HarnessAdapter[] {
    return Array.from(this.adapters.values());
  }

  async detectAll(): Promise<{
    results: HarnessDetectionResult[];
    configEntries: Partial<Record<HarnessType, HarnessConfigEntry>>;
  }> {
    const results = await Promise.all(this.list().map((adapter) => adapter.detect()));
    const configEntries: Partial<Record<HarnessType, HarnessConfigEntry>> = {};
    for (const result of results) {
      configEntries[result.harness] = detectionToConfigEntry(result);
    }
    return { results, configEntries };
  }
}

export function createDefaultAdapterRegistry(options?: DetectorOptions): AdapterRegistry {
  return new AdapterRegistry()
    .register(createAntigravityAdapter({ homeDir: options?.homeDir, env: options?.env }))
    .register(createAgyCliAdapter({ homeDir: options?.homeDir }))
    .register(createClaudeCodeAdapter({ homeDir: options?.homeDir }))
    .register(createClaudeDesktopAdapter(options))
    .register(createCodexAdapter({ homeDir: options?.homeDir }))
    .register(createGeminiCliAdapter(options))
    .register(createKimiAdapter({ homeDir: options?.homeDir, env: options?.env }))
    .register(createZcodeAdapter({ homeDir: options?.homeDir, env: options?.env }))
    .register(createPiAdapter({ homeDir: options?.homeDir }))
    .register(createPiDesktopAdapter({ homeDir: options?.homeDir }))
    .register(createOmpAdapter(options))
    .register(createStepCodeAdapter(options))
    .register(createRaftAdapter(options))
    .register(createCindyAdapter(options))
    .register(createWorkBuddyAdapter({ homeDir: options?.homeDir }))
    .register(createWorkBuddyAiAdapter(options))
    .register(createCodeBuddyAdapter(options))
    .register(createOpenCodeAdapter(options))
    .register(createCursorAdapter(options))
    .register(createClineAdapter(options))
    .register(createDroidAdapter(options))
    .register(createGrokAdapter(options))
    .register(createQoderAdapter(options))
    .register(createQoderCnAdapter(options))
    .register(createDshAdapter(options))
    .register(createHermesAdapter(options))
    .register(createDevinAdapter(options))
    .register(createMiniMaxCodeAdapter(options))
    .register(createDimAdapter(options))
    .register(createLiveAgentAdapter(options))
    .register(createAlmaAdapter(options))
    .register(createOpenMausBotAdapter(options))
    .register(createCatPawAdapter(options));
}
