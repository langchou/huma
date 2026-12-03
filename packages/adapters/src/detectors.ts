import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { createGeminiCliAdapter } from "./gemini-cli/adapter.ts";
import type { AdapterRuntimeOptions } from "./shared/utils.ts";
import type { HarnessAdapter, HarnessDetectionResult } from "./types.ts";

export interface DetectorOptions extends AdapterRuntimeOptions {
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
    candidateRelDirs: [
      ".gemini/antigravity/brain",
      ".gemini/antigravity",
      ".gemini/antigravity-insiders/brain",
      ".gemini/antigravity-insiders",
    ],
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
  return createGeminiCliAdapter(options);
}

export function createAgyCliDetector(options?: DetectorOptions): HarnessAdapter {
  return createDirectoryDetectorAdapter({
    id: "agy-cli",
    displayName: "Antigravity CLI (agy)",
    candidateRelDirs: [
      ".gemini/antigravity-cli/brain",
      ".gemini/antigravity-cli/conversations",
      ".gemini/antigravity-cli",
      ".local/bin/agy",
    ],
    homeDir: options?.homeDir,
  });
}

export function createKimiDetector(options?: DetectorOptions): HarnessAdapter {
  return createDirectoryDetectorAdapter({
    id: "kimi",
    displayName: "Kimi CLI",
    candidateRelDirs: [
      ".kimi/sessions",
      ".kimi",
      ".kimi-code/sessions",
      ".kimi-code",
    ],
    homeDir: options?.homeDir,
  });
}

export function createZcodeDetector(options?: DetectorOptions): HarnessAdapter {
  return createDirectoryDetectorAdapter({
    id: "zcode",
    displayName: "ZCode",
    candidateRelDirs: [
      ".zcode/cli/db/db.sqlite",
      ".zcode/cli",
      ".zcode/v2",
      ".zcode",
    ],
    homeDir: options?.homeDir,
  });
}

export function createPiDetector(options?: DetectorOptions): HarnessAdapter {
  return createDirectoryDetectorAdapter({
    id: "pi",
    displayName: "Pi Coding Agent",
    candidateRelDirs: [".pi/agent/sessions", ".pi/agent", ".pi"],
    homeDir: options?.homeDir,
  });
}

export function createPiDesktopDetector(options?: DetectorOptions): HarnessAdapter {
  return createDirectoryDetectorAdapter({
    id: "pi-desktop",
    displayName: "Pi Desktop",
    candidateRelDirs: [
      ".pi-desktop/pi.sqlite",
      ".pi-desktop/sessions",
      ".pi-desktop",
      "Library/Application Support/pi-desktop",
      ".config/pi-desktop",
    ],
    homeDir: options?.homeDir,
  });
}

export function createWorkBuddyDetector(options?: DetectorOptions): HarnessAdapter {
  return createDirectoryDetectorAdapter({
    id: "workbuddy",
    displayName: "WorkBuddy",
    candidateRelDirs: [
      ".workbuddy/projects",
      ".workbuddy/workbuddy.db",
      ".workbuddy",
      "Library/Application Support/WorkBuddy",
      ".config/workbuddy",
    ],
    homeDir: options?.homeDir,
  });
}
