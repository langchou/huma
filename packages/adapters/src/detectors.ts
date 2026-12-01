import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import type { HarnessAdapter, HarnessDetectionResult } from "./types.ts";

export interface DetectorOptions {
  homeDir?: string;
}

function createDirectoryDetectorAdapter(config: {
  id: HarnessAdapter["id"];
  displayName: string;
  candidateRelDirs: string[];
  homeDir?: string;
}): HarnessAdapter {
  const baseHome = config.homeDir ?? homedir();

  return {
    id: config.id,
    displayName: config.displayName,
    async detect(): Promise<HarnessDetectionResult> {
      for (const rel of config.candidateRelDirs) {
        const full = join(baseHome, rel);
        if (existsSync(full)) {
          return {
            harness: config.id,
            displayName: config.displayName,
            detected: true,
            dataDir: full,
          };
        }
      }
      return {
        harness: config.id,
        displayName: config.displayName,
        detected: false,
        dataDir: null,
      };
    },
  };
}

export function createAntigravityDetector(options?: DetectorOptions): HarnessAdapter {
  return createDirectoryDetectorAdapter({
    id: "antigravity",
    displayName: "Antigravity (Desktop / CLI)",
    candidateRelDirs: [".gemini/antigravity/brain", ".gemini/antigravity"],
    homeDir: options?.homeDir,
  });
}

export function createClaudeCodeDetector(options?: DetectorOptions): HarnessAdapter {
  return createDirectoryDetectorAdapter({
    id: "claude-code",
    displayName: "Claude Code",
    candidateRelDirs: [".claude/projects", ".claude"],
    homeDir: options?.homeDir,
  });
}

export function createCodexDetector(options?: DetectorOptions): HarnessAdapter {
  return createDirectoryDetectorAdapter({
    id: "codex",
    displayName: "Codex CLI",
    candidateRelDirs: [".codex/sessions", ".codex"],
    homeDir: options?.homeDir,
  });
}

export function createGeminiCliDetector(options?: DetectorOptions): HarnessAdapter {
  return createDirectoryDetectorAdapter({
    id: "gemini-cli",
    displayName: "Gemini CLI",
    candidateRelDirs: [".gemini/tmp", ".gemini/settings.json"],
    homeDir: options?.homeDir,
  });
}
