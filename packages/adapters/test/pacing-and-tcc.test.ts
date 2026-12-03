import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { type HarnessType, HumaRepository } from "@huma/core";
import { AdapterRegistry } from "../src/registry.ts";
import { canonicalizePath, pathsMatchProject } from "../src/shared/utils.ts";
import { discoverLiveSessions, ingestLiveSessions } from "../src/sync.ts";
import type {
  ExportedHarnessSession,
  HarnessAdapter,
  RawHarnessSessionSummary,
} from "../src/types.ts";

const tempDirs: string[] = [];

function createTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

function createMockHarnessAdapter(
  id: HarnessType,
  sessions: Array<{ id: string; title: string; updatedAt: string; projectPath: string | null }>,
  counters: { listCalls: number; exportCalls: number },
): HarnessAdapter {
  return {
    id,
    displayName: `Mock ${id}`,
    async detect() {
      return { harness: id, displayName: `Mock ${id}`, detected: true, dataDir: null };
    },
    async listSessions(): Promise<RawHarnessSessionSummary[]> {
      counters.listCalls += 1;
      return sessions.map((s) => ({
        harness: id,
        conversationId: s.id,
        title: s.title,
        projectPath: s.projectPath,
        workspacePaths: s.projectPath ? [s.projectPath] : [],
        updatedAt: s.updatedAt,
        hasTranscript: true,
        hasNativeStore: false,
      }));
    },
    async exportSession(conversationId: string): Promise<ExportedHarnessSession> {
      counters.exportCalls += 1;
      const found = sessions.find((s) => s.id === conversationId)!;
      return {
        meta: {
          title: found.title,
          sourceHarness: id,
          sourceConversationId: found.id,
          codeCommitSha: null,
          codeBranch: null,
          tags: [],
          createdAt: found.updatedAt,
          updatedAt: found.updatedAt,
        },
        projectPath: found.projectPath,
        turns: [
          {
            role: "user",
            content: `Prompt for ${found.id}`,
            createdAt: found.updatedAt,
          },
        ],
        artifacts: [],
        contextMarkdown: `# ${found.title}\n`,
      };
    },
  };
}

describe("Adapter pacing, round-robin harness subsets, wave caps, and TCC path guards", () => {
  test("discoverLiveSessions and ingestLiveSessions scan ONLY the requested harnesses subset", async () => {
    const humaHome = createTempDir("huma-subset-home-");
    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-subset" });

    const countersA = { listCalls: 0, exportCalls: 0 };
    const countersB = { listCalls: 0, exportCalls: 0 };
    const countersC = { listCalls: 0, exportCalls: 0 };

    const registry = new AdapterRegistry();
    registry.register(
      createMockHarnessAdapter(
        "codex",
        [{ id: "cx-1", title: "Codex 1", updatedAt: "2026-12-01T10:00:00.000Z", projectPath: null }],
        countersA,
      ),
    );
    registry.register(
      createMockHarnessAdapter(
        "claude-code",
        [{ id: "cc-1", title: "Claude 1", updatedAt: "2026-12-01T10:01:00.000Z", projectPath: null }],
        countersB,
      ),
    );
    registry.register(
      createMockHarnessAdapter(
        "gemini-cli",
        [{ id: "gm-1", title: "Gemini 1", updatedAt: "2026-12-01T10:02:00.000Z", projectPath: null }],
        countersC,
      ),
    );

    const discovered = await discoverLiveSessions(registry, repo, {
      all: true,
      harnesses: ["codex", "gemini-cli"],
    });
    expect(discovered.map((d) => d.summary.harness).sort()).toEqual(["codex", "gemini-cli"]);
    expect(countersA.listCalls).toBe(1);
    expect(countersB.listCalls).toBe(0);
    expect(countersC.listCalls).toBe(1);

    const ingested = await ingestLiveSessions(registry, repo, {
      all: true,
      harnesses: ["claude-code"],
    });
    expect(ingested.created).toBe(1);
    expect(countersB.listCalls).toBe(1);
    expect(countersB.exportCalls).toBe(1);
    expect(countersA.exportCalls).toBe(0);
    expect(countersC.exportCalls).toBe(0);
  });

  test("ingestLiveSessions caps cold catch-up waves via maxSessions and supports cooperative yieldMs", async () => {
    const humaHome = createTempDir("huma-wave-home-");
    const repo = new HumaRepository({ humaHome });
    await repo.init({ deviceId: "mac-wave" });

    const counters = { listCalls: 0, exportCalls: 0 };
    const fiveSessions = Array.from({ length: 5 }, (_, idx) => ({
      id: `sess-${idx + 1}`,
      title: `Session ${idx + 1}`,
      updatedAt: `2026-12-01T10:0${idx}:00.000Z`,
      projectPath: null,
    }));

    const registry = new AdapterRegistry();
    registry.register(createMockHarnessAdapter("codex", fiveSessions, counters));

    // Wave 1: cap at 2 sessions
    const wave1 = await ingestLiveSessions(registry, repo, {
      all: true,
      maxSessions: 2,
      yieldMs: 2,
    });
    expect(wave1.created).toBe(2);
    expect(wave1.deferred).toBe(3);
    expect(wave1.truncatedByWaveCap).toBe(true);
    expect(counters.exportCalls).toBe(2);

    // Wave 2: fast-skips the 2 already-tracked sessions, ingests next 2
    const wave2 = await ingestLiveSessions(registry, repo, {
      all: true,
      maxSessions: 2,
      yieldMs: 2,
    });
    expect(wave2.unchanged).toBe(2);
    expect(wave2.created).toBe(2);
    expect(wave2.deferred).toBe(1);
    expect(wave2.truncatedByWaveCap).toBe(true);
    expect(counters.exportCalls).toBe(4);

    // Wave 3: fast-skips 4, ingests final 1 -> complete!
    const wave3 = await ingestLiveSessions(registry, repo, {
      all: true,
      maxSessions: 2,
      yieldMs: 2,
    });
    expect(wave3.unchanged).toBe(4);
    expect(wave3.created).toBe(1);
    expect(wave3.deferred).toBeUndefined();
    expect(wave3.truncatedByWaveCap).toBeUndefined();
    expect(counters.exportCalls).toBe(5);
  });

  test("canonicalizePath and pathsMatchProject stay lexical for macOS TCC-protected paths", () => {
    const docsPath = join(homedir(), "Documents", "Codex", "example-project");
    expect(canonicalizePath(docsPath)).toBe(docsPath);
    expect(pathsMatchProject(docsPath, docsPath)).toBe(true);
    expect(pathsMatchProject(join(docsPath, "nested"), docsPath)).toBe(true);
  });
});
