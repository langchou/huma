import type { HarnessConfigEntry, HarnessType } from "@huma/core";
import { createAgyCliAdapter } from "./agy-cli/adapter.ts";
import { createAntigravityAdapter } from "./antigravity/adapter.ts";
import { createClaudeCodeAdapter } from "./claude-code/adapter.ts";
import { createCodexAdapter } from "./codex/adapter.ts";
import {
  createGeminiCliDetector,
  type DetectorOptions,
} from "./detectors.ts";
import { createKimiAdapter } from "./kimi/adapter.ts";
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
    .register(createAntigravityAdapter({ homeDir: options?.homeDir }))
    .register(createAgyCliAdapter({ homeDir: options?.homeDir }))
    .register(createClaudeCodeAdapter({ homeDir: options?.homeDir }))
    .register(createCodexAdapter({ homeDir: options?.homeDir }))
    .register(createGeminiCliDetector(options))
    .register(createKimiAdapter({ homeDir: options?.homeDir }))
    .register(createZcodeAdapter({ homeDir: options?.homeDir }))
    .register(createPiAdapter({ homeDir: options?.homeDir }))
    .register(createPiDesktopAdapter({ homeDir: options?.homeDir }))
    .register(createWorkBuddyAdapter({ homeDir: options?.homeDir }));
}
