import { describe, expect, test } from "bun:test";
import {
  BlobPointerSchema,
  computeTurnId,
  formatTurnFilename,
  getResourceProfileTuning,
  HumaConfigSchema,
  LocaleSchema,
  MergeRecordSchema,
  parseTurnFilename,
  parseYamlWithSchema,
  ProjectMetaSchema,
  ResourceProfileSchema,
  SessionMetaSchema,
  stringifyYaml,
  TurnSchema,
} from "../src/schema/index.ts";

describe("Canonical IR schemas", () => {
  test("validates TurnSchema and produces deterministic turn IDs & filenames", () => {
    const createdAt = "2026-12-01T02:00:00.000Z";
    const id1 = computeTurnId({
      sequence: 1,
      role: "user",
      sourceHarness: "antigravity",
      sourceDevice: "macA",
      createdAt,
      content: "Design huma Phase 1",
    });
    const id2 = computeTurnId({
      sequence: 1,
      role: "user",
      sourceHarness: "antigravity",
      sourceDevice: "macA",
      createdAt,
      content: "Design huma Phase 1",
    });

    expect(id1).toBe(id2);
    expect(id1).toHaveLength(16);

    const turn = TurnSchema.parse({
      id: id1,
      sequence: 1,
      stepIndex: 4,
      role: "user",
      sourceHarness: "antigravity",
      sourceDevice: "macA",
      createdAt,
      model: "gemini-2.5-pro",
      content: "Design huma Phase 1",
      thinking: null,
      usage: { inputTokens: 120, outputTokens: 340, totalTokens: 460 },
    });

    expect(turn.schemaVersion).toBe(1);
    expect(turn.type).toBe("message");
    expect(turn.status).toBe("completed");

    const filename = formatTurnFilename(turn.sequence, "MacBook Pro.local", turn.id);
    expect(filename).toBe(`0001_macbook-pro_${turn.id.slice(0, 6)}.json`);

    const parsed = parseTurnFilename(filename);
    expect(parsed).toEqual({
      sequence: 1,
      deviceId: "macbook-pro",
      shortId: turn.id.slice(0, 6),
    });
  });

  test("round-trips ProjectMeta and SessionMeta through YAML", () => {
    const now = "2026-12-01T02:10:00.000Z";
    const project = ProjectMetaSchema.parse({
      fingerprint: "huma-a1b2c3d4e5f6",
      name: "huma",
      kind: "git",
      gitRootCommit: "1234567890abcdef1234567890abcdef12345678",
      gitRemoteUrl: "github.com/acme/huma",
      harnesses: ["antigravity", "claude-code"],
      createdAt: now,
      updatedAt: now,
    });

    const projectYaml = stringifyYaml(project);
    expect(parseYamlWithSchema(projectYaml, ProjectMetaSchema)).toEqual(project);

    const session = SessionMetaSchema.parse({
      id: "550e8400-e29b-41d4-a716-446655440000",
      slug: "phase-1-core-engine",
      title: "Phase 1 Core Engine",
      sourceHarness: "antigravity",
      sourceConversationId: "conv-123",
      sourceDevice: "mac-a",
      codeCommitSha: "abcdef123456",
      codeBranch: "main",
      tags: ["mvp", "core"],
      createdAt: now,
      updatedAt: now,
    });

    const sessionYaml = stringifyYaml(session);
    expect(parseYamlWithSchema(sessionYaml, SessionMetaSchema)).toEqual(session);
  });

  test("validates BlobPointerSchema and MergeRecordSchema and rejects invalid inputs", () => {
    const validSha = "a".repeat(64);
    const pointer = BlobPointerSchema.parse({
      sha256: validSha,
      sizeBytes: 2_500_000,
      mimeType: "image/png",
      originalFilename: "mockup.png",
      storageKey: `blobs/sha256/aa/${validSha}`,
    });
    expect(pointer.type).toBe("huma-blob-pointer");

    expect(() =>
      BlobPointerSchema.parse({
        sha256: "not-a-sha256",
        sizeBytes: 100,
        originalFilename: "x.bin",
        storageKey: "blobs/x",
      }),
    ).toThrow();

    const mergeRecord = MergeRecordSchema.parse({
      id: "merge-001",
      mergedAt: "2026-12-01T03:00:00.000Z",
      baseCommit: "1111111",
      oursBranch: "main",
      oursCommit: "2222222",
      theirsBranch: "device/macB",
      theirsCommit: "3333333",
      strategy: "semantic-llm",
      llmProvider: "gemini",
      conflictsResolved: [
        {
          topic: "CLI parser choice",
          resolution: "Use commander for subcommand clarity",
          chosenSide: "ours",
        },
      ],
      summary: "Merged macB storage transport design with main CLI structure.",
    });
    expect(mergeRecord.conflictsResolved).toHaveLength(1);
  });

  test("supports optional language field on HumaConfigSchema with backward compatibility", () => {
    const now = "2026-12-01T04:00:00.000Z";
    const legacyConfig = HumaConfigSchema.parse({
      deviceId: "mac-a",
      deviceName: "MacBook Pro",
      createdAt: now,
      updatedAt: now,
    });
    expect(legacyConfig.language).toBeUndefined();

    const zhConfig = HumaConfigSchema.parse({
      deviceId: "mac-a",
      deviceName: "MacBook Pro",
      language: "zh-CN",
      createdAt: now,
      updatedAt: now,
    });
    expect(zhConfig.language).toBe("zh-CN");
    expect(LocaleSchema.parse("en")).toBe("en");
    expect(LocaleSchema.parse("zh-CN")).toBe("zh-CN");
    expect(() => LocaleSchema.parse("fr-FR")).toThrow();
  });

  test("preserves idleSeconds, intervalSeconds, and unknown desktop keys on HumaConfigSchema", () => {
    const now = "2026-12-02T04:00:00.000Z";
    const parsed = HumaConfigSchema.parse({
      deviceId: "mac-a",
      deviceName: "MacBook Pro",
      idleSeconds: 90,
      intervalSeconds: 15,
      futureDesktopSetting: "keep-me",
      createdAt: now,
      updatedAt: now,
    });
    expect(parsed.idleSeconds).toBe(90);
    expect(parsed.intervalSeconds).toBe(15);
    expect((parsed as Record<string, unknown>).futureDesktopSetting).toBe("keep-me");
  });

  test("validates ResourceProfileSchema and returns exact pacing knobs from getResourceProfileTuning", () => {
    expect(ResourceProfileSchema.parse(undefined)).toBe("balanced");
    expect(ResourceProfileSchema.parse("eco")).toBe("eco");
    expect(ResourceProfileSchema.parse("balanced")).toBe("balanced");
    expect(ResourceProfileSchema.parse("fast")).toBe("fast");
    expect(() => ResourceProfileSchema.parse("turbo")).toThrow();

    expect(getResourceProfileTuning("eco")).toEqual({
      profile: "eco",
      startupDelayMs: 5000,
      pollIntervalMs: 90_000,
      harnessesPerPoll: 1,
      maxSessionsPerWave: 15,
      yieldBetweenItemsMs: 35,
      uploadConcurrency: 1,
      uploadPacingMs: 120,
      osQos: "background",
    });

    expect(getResourceProfileTuning("balanced")).toEqual({
      profile: "balanced",
      startupDelayMs: 3000,
      pollIntervalMs: 60_000,
      harnessesPerPoll: 2,
      maxSessionsPerWave: 25,
      yieldBetweenItemsMs: 15,
      uploadConcurrency: 2,
      uploadPacingMs: 45,
      osQos: "utility",
    });

    expect(getResourceProfileTuning(undefined)).toEqual(getResourceProfileTuning("balanced"));

    expect(getResourceProfileTuning("fast")).toEqual({
      profile: "fast",
      startupDelayMs: 500,
      pollIntervalMs: 30_000,
      harnessesPerPoll: 99,
      maxSessionsPerWave: 0,
      yieldBetweenItemsMs: 0,
      uploadConcurrency: 4,
      uploadPacingMs: 0,
      osQos: "normal",
    });

    const now = "2026-12-03T08:00:00.000Z";
    const configWithProfile = HumaConfigSchema.parse({
      deviceId: "mac-a",
      deviceName: "MacBook Pro",
      resourceProfile: "eco",
      createdAt: now,
      updatedAt: now,
    });
    expect(configWithProfile.resourceProfile).toBe("eco");
  });
});
