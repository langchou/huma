import { afterEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createDefaultAdapterRegistry } from "../src/index.ts";

const tempDirs: string[] = [];

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("AdapterRegistry harness detection", () => {
  test("detects installed harnesses inside configured home directory without false positives", async () => {
    const fakeHome = mkdtempSync(join(tmpdir(), "huma-fake-home-"));
    tempDirs.push(fakeHome);

    mkdirSync(join(fakeHome, ".gemini", "antigravity", "brain"), { recursive: true });
    // Antigravity shares ~/.gemini/settings.json — must NOT trigger gemini-cli!
    writeFileSync(join(fakeHome, ".gemini", "settings.json"), '{"theme":"dark"}', "utf-8");
    mkdirSync(join(fakeHome, ".claude", "projects"), { recursive: true });

    const registry = createDefaultAdapterRegistry({ homeDir: fakeHome });
    const { results, configEntries } = await registry.detectAll();

    expect(results).toHaveLength(33);
    expect(configEntries.antigravity?.detected).toBe(true);
    expect(configEntries.antigravity?.dataDir).toBe(
      join(fakeHome, ".gemini", "antigravity", "brain"),
    );
    expect(configEntries["claude-code"]?.detected).toBe(true);
    expect(configEntries.codex?.detected).toBe(false);
    expect(configEntries["gemini-cli"]?.detected).toBe(false);
    expect(configEntries["agy-cli"]?.detected).toBe(false);
    expect(configEntries.kimi?.detected).toBe(false);
    expect(configEntries.zcode?.detected).toBe(false);
    expect(configEntries.pi?.detected).toBe(false);
    expect(configEntries["pi-desktop"]?.detected).toBe(false);
    expect(configEntries.workbuddy?.detected).toBe(false);
    expect(configEntries.opencode?.detected).toBe(false);
    expect(configEntries.cursor?.detected).toBe(false);
    expect(configEntries.stepcode?.detected).toBe(false);
    expect(configEntries.catpaw?.detected).toBe(false);
  });

  test("detects core 10 harnesses when their session/data stores exist", async () => {
    const fakeHome = mkdtempSync(join(tmpdir(), "huma-fake-home-all-"));
    tempDirs.push(fakeHome);

    mkdirSync(join(fakeHome, ".gemini", "antigravity", "brain"), { recursive: true });
    mkdirSync(join(fakeHome, ".gemini", "antigravity-cli", "brain"), { recursive: true });
    mkdirSync(join(fakeHome, ".claude", "projects"), { recursive: true });
    mkdirSync(join(fakeHome, ".codex", "sessions"), { recursive: true });
    mkdirSync(join(fakeHome, ".gemini", "tmp", "proj-hash", "chats"), { recursive: true });
    writeFileSync(
      join(fakeHome, ".gemini", "tmp", "proj-hash", "chats", "session-001.json"),
      JSON.stringify({ sessionId: "gem-1", messages: [{ type: "user", content: "hi" }] }),
      "utf-8",
    );
    mkdirSync(join(fakeHome, ".kimi", "sessions"), { recursive: true });
    mkdirSync(join(fakeHome, ".zcode", "cli"), { recursive: true });
    mkdirSync(join(fakeHome, ".pi", "agent", "sessions"), { recursive: true });
    mkdirSync(join(fakeHome, ".pi-desktop", "sessions"), { recursive: true });
    mkdirSync(join(fakeHome, ".workbuddy", "projects"), { recursive: true });

    const registry = createDefaultAdapterRegistry({ homeDir: fakeHome });
    const { results, configEntries } = await registry.detectAll();

    expect(results).toHaveLength(33);
    for (const id of [
      "antigravity",
      "agy-cli",
      "claude-code",
      "codex",
      "gemini-cli",
      "kimi",
      "zcode",
      "pi",
      "pi-desktop",
      "workbuddy",
    ] as const) {
      expect(configEntries[id]?.detected).toBe(true);
    }
  });
});
