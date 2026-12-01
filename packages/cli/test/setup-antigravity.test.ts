import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { formatCheckoutOutput } from "../src/format.ts";
import { installAntigravitySkill, uninstallAntigravitySkill } from "../src/setup.ts";

const CLI_ENTRY = resolve(import.meta.dir, "../src/index.ts");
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

describe("huma setup antigravity & checkout output clarity", () => {
  test("installs and uninstalls the huma Skill into <harnessHome>/.gemini/config/skills/huma/SKILL.md", async () => {
    const harnessHome = createTempDir("huma-setup-harness-");

    const installed = installAntigravitySkill(harnessHome);
    expect(installed.action).toBe("installed");
    expect(installed.skillPath).toBe(join(harnessHome, ".gemini", "config", "skills", "huma", "SKILL.md"));
    expect(existsSync(installed.skillPath)).toBe(true);
    const content = readFileSync(installed.skillPath, "utf-8");
    expect(content).toContain("name: huma");
    expect(content).toContain("ConversationService/CreateConversation");
    expect(content).toContain("conversation://<conversationId>");

    // CLI invocation with --json works cleanly too
    const proc = Bun.spawn(["bun", "run", CLI_ENTRY, "setup", "antigravity", "--json"], {
      env: { ...process.env, HUMA_HARNESS_HOME: harnessHome },
      stdout: "pipe",
      stderr: "pipe",
    });
    const stdout = await new Response(proc.stdout).text();
    expect(await proc.exited).toBe(0);
    expect(JSON.parse(stdout).action).toBe("installed");

    const removed = uninstallAntigravitySkill(harnessHome);
    expect(removed.action).toBe("uninstalled");
    expect(existsSync(installed.skillPath)).toBe(false);

    const removedAgain = uninstallAntigravitySkill(harnessHome);
    expect(removedAgain.action).toBe("not_installed");
  });

  test("clearly distinguishes handoff-only fallback from sidebar ConversationService restore", () => {
    const baseSnapshot = {
      ref: "HEAD",
      commitSha: "abcdef1234567890abcdef1234567890abcdef12",
      projectFingerprint: "huma-123456789abc",
      projectMeta: {
        schemaVersion: 1 as const,
        fingerprint: "huma-123456789abc",
        name: "huma",
        kind: "git" as const,
        gitRootCommit: null,
        gitRemoteUrl: null,
        harnesses: ["antigravity" as const],
        createdAt: "2026-12-01T00:00:00Z",
        updatedAt: "2026-12-01T00:00:00Z",
      },
      meta: {
        schemaVersion: 1 as const,
        id: "sess-1",
        slug: "demo-session",
        title: "Demo Session",
        sourceHarness: "antigravity" as const,
        sourceConversationId: "conv-old",
        sourceDevice: "mac-a",
        codeCommitSha: null,
        codeBranch: null,
        tags: [],
        createdAt: "2026-12-01T00:00:00Z",
        updatedAt: "2026-12-01T00:00:00Z",
      },
      turns: [],
      artifacts: [],
      context: "",
      merges: [],
    };

    const handoffOut = formatCheckoutOutput({
      kind: "session_restored",
      snapshot: baseSnapshot,
      restore: {
        harness: "antigravity",
        mode: "handoff",
        handoffBundle: {
          bundleDir: "/tmp/handoff",
          handoffPath: "/tmp/handoff/HANDOFF.md",
          artifactsDir: "/tmp/handoff/artifacts",
          promptText: "hi",
          artifacts: [],
          missingBlobs: [],
        },
        launchCommand: 'agy -i "$(cat "/tmp/handoff/HANDOFF.md")"',
        instructions: "",
      },
    });
    expect(handoffOut).toContain("Prepared session handoff");
    expect(handoffOut).toContain("External terminals cannot directly add items to the Antigravity sidebar");
    expect(handoffOut).toContain("huma setup antigravity");
    expect(handoffOut).toContain("--exec");

    const sidebarOut = formatCheckoutOutput({
      kind: "session_restored",
      snapshot: baseSnapshot,
      restore: {
        harness: "antigravity",
        mode: "conversation-service",
        conversationId: "conv-new-999",
        handoffBundle: {
          bundleDir: "/tmp/handoff",
          handoffPath: "/tmp/handoff/HANDOFF.md",
          artifactsDir: "/tmp/handoff/artifacts",
          promptText: "hi",
          artifacts: [],
          missingBlobs: [],
        },
        instructions: "",
      },
    });
    expect(sidebarOut).toContain("Restored into Antigravity sidebar");
    expect(sidebarOut).toContain("conv-new-999");
    expect(sidebarOut).not.toContain("External terminals cannot directly add items");
  });
});
