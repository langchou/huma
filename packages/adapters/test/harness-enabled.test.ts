import { afterEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { type HarnessType, HumaRepository } from "@huma/core";
import {
  AdapterRegistry,
  AgyCliAdapter,
  AntigravityAdapter,
  discoverLiveSessions,
  type HarnessAdapter,
  ingestLiveSessions,
} from "../src/index.ts";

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

interface SpyAdapterStats {
  detectCalls: number;
  listCalls: number;
  exportCalls: number;
}

function createSpyAdapter(
  id: HarnessType,
  convId: string,
  title: string,
): { adapter: HarnessAdapter; stats: SpyAdapterStats } {
  const stats: SpyAdapterStats = { detectCalls: 0, listCalls: 0, exportCalls: 0 };
  const updatedAt = "2026-12-02T10:00:00.000Z";

  const adapter: HarnessAdapter = {
    id,
    displayName: `Mock ${id}`,
    async detect() {
      stats.detectCalls += 1;
      return {
        harness: id,
        displayName: `Mock ${id}`,
        detected: true,
        dataDir: `/mock/${id}`,
      };
    },
    async listSessions() {
      stats.listCalls += 1;
      return [
        {
          harness: id,
          conversationId: convId,
          title,
          projectPath: null,
          workspacePaths: [],
          updatedAt,
          hasTranscript: true,
        },
      ];
    },
    async exportSession(conversationId) {
      stats.exportCalls += 1;
      return {
        meta: {
          title,
          sourceHarness: id,
          sourceConversationId: conversationId,
          codeCommitSha: null,
          codeBranch: null,
          tags: [id],
          createdAt: updatedAt,
          updatedAt,
        },
        projectPath: null,
        turns: [
          {
            role: "user",
            content: `Hello from ${id}`,
            createdAt: updatedAt,
            sourceHarness: id,
          },
          {
            role: "assistant",
            content: `Reply from ${id}`,
            createdAt: updatedAt,
            sourceHarness: id,
          },
        ],
        artifacts: [],
      };
    },
  };

  return { adapter, stats };
}

function seedAntigravitySession(baseDir: string, convId: string, label: string): void {
  const logsDir = join(baseDir, "brain", convId, ".system_generated", "logs");
  const convsDir = join(baseDir, "conversations");
  mkdirSync(logsDir, { recursive: true });
  mkdirSync(convsDir, { recursive: true });

  const ts = "2026-12-02T09:00:00.000Z";
  writeFileSync(
    join(logsDir, "transcript.jsonl"),
    [
      JSON.stringify({
        step_index: 0,
        type: "USER_INPUT",
        status: "DONE",
        created_at: ts,
        content: `Prompt for ${label}`,
      }),
      JSON.stringify({
        step_index: 1,
        type: "PLANNER_RESPONSE",
        status: "DONE",
        created_at: ts,
        content: `Response for ${label}`,
      }),
    ].join("\n") + "\n",
    "utf-8",
  );
  // Seed a binary native `.pb` mirror payload on disk
  writeFileSync(join(convsDir, `${convId}.pb`), Buffer.from(`fake-pb-${label}`));
}

describe("Per-harness enabled/disabled enforcement in sync", () => {
  test("skips harnesses with enabled === false in discoverLiveSessions and ingestLiveSessions while keeping enabled and omitted harnesses active", async () => {
    const humaHome = createTempDir("huma-enabled-home-");
    const repo = new HumaRepository({ humaHome });
    await repo.init({
      deviceId: "mac-optin",
      detectedHarnesses: {
        codex: { detected: true, enabled: false, dataDir: "/mock/codex" },
        "claude-code": { detected: true, enabled: true, dataDir: "/mock/claude-code" },
        // kimi intentionally omitted from config.harnesses -> should remain enabled by default
      },
    });

    const codex = createSpyAdapter("codex", "codex-conv-001", "Disabled Codex Session");
    const claude = createSpyAdapter("claude-code", "claude-conv-001", "Enabled Claude Session");
    const kimi = createSpyAdapter("kimi", "kimi-conv-001", "Omitted-Config Kimi Session");

    const registry = new AdapterRegistry()
      .register(codex.adapter)
      .register(claude.adapter)
      .register(kimi.adapter);

    const discovered = await discoverLiveSessions(registry, repo, { all: true });
    expect(discovered.map((s) => s.summary.harness).sort()).toEqual(["claude-code", "kimi"]);
    // Disabled harness must not even be probed or listed
    expect(codex.stats.detectCalls).toBe(0);
    expect(codex.stats.listCalls).toBe(0);

    const ingested = await ingestLiveSessions(registry, repo, { all: true });
    expect(ingested.created).toBe(2);
    expect(ingested.imported.map((i) => i.session.sourceHarness).sort()).toEqual([
      "claude-code",
      "kimi",
    ]);
    expect(codex.stats.detectCalls).toBe(0);
    expect(codex.stats.listCalls).toBe(0);
    expect(codex.stats.exportCalls).toBe(0);

    const tracked = repo.listSessions({ all: true });
    expect(tracked.map((s) => s.meta.sourceHarness).sort()).toEqual(["claude-code", "kimi"]);
  });

  test("allows explicit harness target or includeDisabled: true to discover and ingest disabled harnesses", async () => {
    const humaHome = createTempDir("huma-override-home-");
    const repo = new HumaRepository({ humaHome });
    await repo.init({
      deviceId: "mac-override",
      detectedHarnesses: {
        codex: { detected: true, enabled: false, dataDir: "/mock/codex" },
        "claude-code": { detected: true, enabled: false, dataDir: "/mock/claude-code" },
      },
    });

    const codex = createSpyAdapter("codex", "codex-conv-002", "Explicit Codex Session");
    const claude = createSpyAdapter("claude-code", "claude-conv-002", "Explicit Claude Session");
    const registry = new AdapterRegistry().register(codex.adapter).register(claude.adapter);

    // Default: both disabled -> empty discovery and zero ingestion
    expect(await discoverLiveSessions(registry, repo, { all: true })).toHaveLength(0);
    const defaultIngest = await ingestLiveSessions(registry, repo, { all: true });
    expect(defaultIngest.created).toBe(0);
    expect(codex.stats.exportCalls).toBe(0);
    expect(claude.stats.exportCalls).toBe(0);

    // Explicit `harness: "codex"` works even though codex is disabled
    const targetedDiscover = await discoverLiveSessions(registry, repo, {
      all: true,
      harness: "codex",
    });
    expect(targetedDiscover.map((s) => s.summary.harness)).toEqual(["codex"]);

    const targetedIngest = await ingestLiveSessions(registry, repo, {
      all: true,
      harness: "codex",
    });
    expect(targetedIngest.created).toBe(1);
    expect(targetedIngest.imported[0]?.session.sourceHarness).toBe("codex");
    expect(claude.stats.exportCalls).toBe(0);

    // Explicit `includeDisabled: true` discovers and ingests all disabled harnesses
    const includeAllDiscover = await discoverLiveSessions(registry, repo, {
      all: true,
      includeDisabled: true,
    });
    expect(includeAllDiscover.map((s) => s.summary.harness).sort()).toEqual([
      "claude-code",
      "codex",
    ]);

    const includeAllIngest = await ingestLiveSessions(registry, repo, {
      all: true,
      includeDisabled: true,
    });
    expect(includeAllIngest.created).toBe(1); // claude-code created; codex already tracked
    expect(repo.listSessions({ all: true }).map((s) => s.meta.sourceHarness).sort()).toEqual([
      "claude-code",
      "codex",
    ]);
  });

  test("preserves existing behavior when repo is uninitialized or enabled key is omitted in config.json", async () => {
    const humaHome = createTempDir("huma-uninit-omitted-");
    const repo = new HumaRepository({ humaHome });
    const claude = createSpyAdapter("claude-code", "claude-conv-003", "Uninitialized Claude");
    const registry = new AdapterRegistry().register(claude.adapter);

    // Uninitialized repo -> discovers normally without requiring config.json
    const beforeInit = await discoverLiveSessions(registry, repo, { all: true });
    expect(beforeInit).toHaveLength(1);
    expect(beforeInit[0]?.summary.harness).toBe("claude-code");

    // Initialize and strip the `enabled` property on disk to simulate legacy config.json
    await repo.init({ deviceId: "mac-legacy" });
    const raw = JSON.parse(readFileSync(repo.paths.configPath, "utf-8")) as {
      harnesses: Record<string, Record<string, unknown>>;
    };
    raw.harnesses["claude-code"] = { detected: true, dataDir: "/mock/claude-code" };
    writeFileSync(repo.paths.configPath, `${JSON.stringify(raw, null, 2)}\n`, "utf-8");

    const afterLegacyConfig = await discoverLiveSessions(registry, repo, { all: true });
    expect(afterLegacyConfig).toHaveLength(1);
    const ingestLegacy = await ingestLiveSessions(registry, repo, { all: true });
    expect(ingestLegacy.created).toBe(1);
  });

  test("disabling antigravity or agy-cli skips discovery, ingestion, and native mirror capture", async () => {
    const humaHome = createTempDir("huma-agy-disabled-home-");
    const fakeUserHome = createTempDir("huma-agy-user-home-");
    const desktopDir = join(fakeUserHome, ".gemini", "antigravity");
    const cliDir = join(fakeUserHome, ".gemini", "antigravity-cli");

    const deskConvId = "11111111-2222-3333-4444-555555555551";
    const cliConvId = "11111111-2222-3333-4444-555555555552";
    seedAntigravitySession(desktopDir, deskConvId, "desktop");
    seedAntigravitySession(cliDir, cliConvId, "cli");

    const repo = new HumaRepository({ humaHome });
    await repo.init({
      deviceId: "mac-agy-optin",
      detectedHarnesses: {
        antigravity: { detected: true, enabled: false, dataDir: desktopDir },
        "agy-cli": { detected: true, enabled: true, dataDir: cliDir },
      },
    });

    const registry = new AdapterRegistry()
      .register(new AntigravityAdapter({ homeDir: fakeUserHome }))
      .register(new AgyCliAdapter({ homeDir: fakeUserHome }));

    // 1. Desktop antigravity is disabled; only agy-cli is discovered & ingested (with its native mirror)
    const live1 = await discoverLiveSessions(registry, repo, { all: true });
    expect(live1.map((s) => s.summary.harness)).toEqual(["agy-cli"]);

    const ingest1 = await ingestLiveSessions(registry, repo, { all: true });
    expect(ingest1.created).toBe(1);
    expect(ingest1.imported[0]?.session.sourceHarness).toBe("agy-cli");
    const cliDetail = repo.getSession(
      ingest1.imported[0]!.projectFingerprint,
      ingest1.imported[0]!.session.slug,
    )!;
    expect(cliDetail.artifacts).toContain(".huma-native/agy-cli/conversation.pb");
    expect(repo.listSessions({ all: true }).some((s) => s.meta.sourceHarness === "antigravity")).toBe(
      false,
    );

    // 2. Disable agy-cli too -> neither antigravity nor agy-cli is discovered or ingested
    const cfg = repo.loadConfig();
    cfg.harnesses["agy-cli"] = { detected: true, enabled: false, dataDir: cliDir };
    repo.saveConfig(cfg);

    expect(await discoverLiveSessions(registry, repo, { all: true })).toHaveLength(0);
    const ingest2 = await ingestLiveSessions(registry, repo, { all: true });
    expect(ingest2.created).toBe(0);
    expect(ingest2.updated).toBe(0);
    expect(ingest2.unchanged).toBe(0);

    // 3. Explicit harness: "antigravity" still captures its session & native mirror when asked directly
    const explicitIngest = await ingestLiveSessions(registry, repo, {
      all: true,
      harness: "antigravity",
    });
    expect(explicitIngest.created).toBe(1);
    const deskDetail = repo.getSession(
      explicitIngest.imported[0]!.projectFingerprint,
      explicitIngest.imported[0]!.session.slug,
    )!;
    expect(deskDetail.artifacts).toContain(".huma-native/antigravity/conversation.pb");
  });

  test("re-initializing HumaRepository preserves explicit enabled: false across re-detection", async () => {
    const humaHome = createTempDir("huma-reinit-preserve-");
    const repo = new HumaRepository({ humaHome });

    await repo.init({
      deviceId: "mac-reinit",
      detectedHarnesses: {
        antigravity: { detected: true, enabled: true, dataDir: "/fake/.gemini/antigravity" },
        codex: { detected: true, enabled: false, dataDir: "/fake/.codex" },
      },
    });

    // User disconnects antigravity in config.json / Desktop GUI
    const cfg = repo.loadConfig();
    cfg.harnesses.antigravity = {
      detected: true,
      enabled: false,
      dataDir: "/fake/.gemini/antigravity",
    };
    repo.saveConfig(cfg);

    // Re-running init with fresh disk detection (`enabled: true`) must NOT clobber `enabled: false`
    const reinit = await repo.init({
      detectedHarnesses: {
        antigravity: {
          detected: true,
          enabled: true,
          dataDir: "/fake/.gemini/antigravity-updated",
        },
        codex: { detected: true, enabled: true, dataDir: "/fake/.codex" },
        "claude-code": { detected: true, enabled: true, dataDir: "/fake/.claude" },
      },
    });

    expect(reinit.alreadyInitialized).toBe(true);
    expect(reinit.config.harnesses.antigravity?.enabled).toBe(false);
    expect(reinit.config.harnesses.antigravity?.dataDir).toBe("/fake/.gemini/antigravity-updated");
    expect(reinit.config.harnesses.codex?.enabled).toBe(false);
    expect(reinit.config.harnesses["claude-code"]?.enabled).toBe(true);
  });
});
