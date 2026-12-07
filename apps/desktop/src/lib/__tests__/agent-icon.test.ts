import { describe, expect, test } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  AGENT_COLOR_GROUPS,
  AGENT_VISUAL_REGISTRY,
  ALL_HARNESS_TYPES,
  filterConnectedAgents,
  filterDetectedAgents,
  getAgentVisual,
  resolveAuditEntryHarness,
  shortenHomePath,
  splitCatalogAgents,
  splitDetectedByConnection,
} from "../agent-icons-data.ts";
import { getHarnessMeta, HARNESS_META } from "../i18n.ts";
import { formatIpcError, stripAnsi } from "../ipc.ts";
import type { DetectedHarnessInfo, HarnessType } from "../types.ts";

const EXPECTED_35_AGENTS: readonly HarnessType[] = [
  // Existing 11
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
  "manual",
  // 23 from Magpie
  "claude-desktop",
  "qoder",
  "qoder-cn",
  "omp",
  "stepcode",
  "raft",
  "cindy",
  "codebuddy",
  "workbuddy-ai",
  "opencode",
  "cursor",
  "cline",
  "droid",
  "grok",
  "dsh",
  "hermes",
  "devin",
  "minimax-code",
  "dim",
  "liveagent",
  "alma",
  "openmausbot",
  "catpaw",
  // T3 Code
  "t3code",
];

function relativeLuminance(hex: string): number {
  const clean = hex.trim().replace(/^#/, "");
  const r = parseInt(clean.slice(0, 2), 16) / 255;
  const g = parseInt(clean.slice(2, 4), 16) / 255;
  const b = parseInt(clean.slice(4, 6), 16) / 255;
  const toLinear = (c: number) =>
    c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
  return 0.2126 * toLinear(r) + 0.7152 * toLinear(g) + 0.0722 * toLinear(b);
}

function contrastRatio(hexA: string, hexB: string): number {
  const l1 = relativeLuminance(hexA);
  const l2 = relativeLuminance(hexB);
  const bright = Math.max(l1, l2);
  const dark = Math.min(l1, l2);
  return (bright + 0.05) / (dark + 0.05);
}

function parseTokensFromBlock(block: string): Record<string, string> {
  const map: Record<string, string> = {};
  const re = /(--agent-[a-z-]+)\s*:\s*(#[0-9a-fA-F]{6})\s*;/g;
  for (const match of block.matchAll(re)) {
    map[match[1]] = match[2];
  }
  return map;
}

describe("35-agent visual registry & harmonized tokens", () => {
  test("covers all 35 shared HarnessType slugs with distinct SVG marks and metadata", () => {
    expect(ALL_HARNESS_TYPES.length).toBe(35);
    expect(new Set(ALL_HARNESS_TYPES)).toEqual(new Set(EXPECTED_35_AGENTS));

    const geometrySignatures = new Set<string>();
    for (const slug of EXPECTED_35_AGENTS) {
      const spec = AGENT_VISUAL_REGISTRY[slug];
      expect(spec).toBeDefined();
      expect(spec.id).toBe(slug);
      expect(spec.displayName.trim().length).toBeGreaterThan(0);
      expect(AGENT_COLOR_GROUPS).toContain(spec.group);
      expect(spec.fgVar).toBe(`var(--agent-${spec.group}-fg)`);
      expect(spec.softVar).toBe(`var(--agent-${spec.group}-soft)`);
      expect(spec.elements.length).toBeGreaterThan(0);

      const meta = HARNESS_META[slug];
      expect(meta).toBeDefined();
      expect(meta.id).toBe(slug);
      expect(meta.displayName).toBe(spec.displayName);
      expect(meta.color).toBe(spec.fgVar);
      expect(meta.softColor).toBe(spec.softVar);

      expect(getAgentVisual(slug).id).toBe(slug);
      expect(getHarnessMeta(slug).id).toBe(slug);

      const signature = JSON.stringify(spec.elements);
      expect(geometrySignatures.has(signature)).toBe(false);
      geometrySignatures.add(signature);
    }

    expect(geometrySignatures.size).toBe(35);

    // Unknown slug falls back cleanly without throwing
    expect(getAgentVisual("future-agent").displayName).toBe("future-agent");
    expect(getHarnessMeta("future-agent").displayName).toBe("future-agent");
  });

  test("bundles official raster icon asset for T3 Code and registers t3code/t3-code aliases", () => {
    const t3IconPath = resolve(import.meta.dir, "../../assets/agent-icons/t3code.png");
    expect(existsSync(t3IconPath)).toBe(true);

    const assetsTs = readFileSync(
      resolve(import.meta.dir, "../../components/agent-icon-assets.ts"),
      "utf8",
    );
    expect(assetsTs).toContain('import t3codePng from "../assets/agent-icons/t3code.png";');
    expect(assetsTs).toContain('t3code: { src: t3codePng, kind: "raster" }');
    expect(assetsTs).toContain('"t3-code": { src: t3codePng, kind: "raster" }');
  });

  test("defines Light, explicit Dark, and system Dark --agent tokens in tokens.css with >=4.5:1 WCAG contrast", () => {
    const tokensCssPath = resolve(import.meta.dir, "../../styles/tokens.css");
    const css = readFileSync(tokensCssPath, "utf8");

    const darkSplit = css.split(':root[data-theme="dark"]');
    expect(darkSplit.length).toBe(2);
    const lightBlock = darkSplit[0];

    const mediaSplit = darkSplit[1].split("@media (prefers-color-scheme: dark)");
    expect(mediaSplit.length).toBe(2);
    const explicitDarkBlock = mediaSplit[0];
    const systemDarkBlock = mediaSplit[1];

    const lightTokens = parseTokensFromBlock(lightBlock);
    const darkTokens = parseTokensFromBlock(explicitDarkBlock);
    const systemDarkTokens = parseTokensFromBlock(systemDarkBlock);

    for (const group of AGENT_COLOR_GROUPS) {
      const fgKey = `--agent-${group}-fg`;
      const softKey = `--agent-${group}-soft`;

      expect(lightTokens[fgKey]).toBeDefined();
      expect(lightTokens[softKey]).toBeDefined();
      expect(darkTokens[fgKey]).toBeDefined();
      expect(darkTokens[softKey]).toBeDefined();
      expect(systemDarkTokens[fgKey]).toBe(darkTokens[fgKey]);
      expect(systemDarkTokens[softKey]).toBe(darkTokens[softKey]);

      // Light mode: >= 4.5:1 on #ffffff card surface AND on its own soft emblem background
      expect(contrastRatio(lightTokens[fgKey], "#ffffff")).toBeGreaterThanOrEqual(4.5);
      expect(contrastRatio(lightTokens[fgKey], lightTokens[softKey])).toBeGreaterThanOrEqual(4.5);

      // Dark mode: >= 4.5:1 on #232327 card surface AND on its own soft emblem background
      expect(contrastRatio(darkTokens[fgKey], "#232327")).toBeGreaterThanOrEqual(4.5);
      expect(contrastRatio(darkTokens[fgKey], darkTokens[softKey])).toBeGreaterThanOrEqual(4.5);
    }
  });

  test("app.css removes horizontal scrolling from agent filter UI chrome", () => {
    const appCssPath = resolve(import.meta.dir, "../../styles/app.css");
    const css = readFileSync(appCssPath, "utf8");

    expect(css).not.toContain(".agent-filter-row");

    // Only raw diff viewer (<pre class="diff-pre">) may use overflow-x: auto
    const overflowXAutoMatches = [...css.matchAll(/overflow-x\s*:\s*auto/g)];
    expect(overflowXAutoMatches.length).toBe(1);
  });
});

describe("ANSI escape stripping in stripAnsi and formatIpcError", () => {
  test("strips CSI color codes, OSC hyperlinks, and 8-bit CSI from wrangler/CLI errors", () => {
    const rawWrangler =
      "\x1b[31m✗ \x1b[41;31mERROR\x1b[0m: Missing file or directory: /.wrangler/cache";
    expect(stripAnsi(rawWrangler)).toBe(
      "✗ ERROR: Missing file or directory: /.wrangler/cache",
    );

    const withOsc =
      "\x1b]8;;https://developers.cloudflare.com\x07Cloudflare Docs\x1b]8;;\x07 failed \u009b33mretry\u009b0m";
    expect(stripAnsi(withOsc)).toBe("Cloudflare Docs failed retry");

    // Normal bracketed text must remain untouched
    expect(stripAnsi("[warn] remote timeout (attempt 2)")).toBe(
      "[warn] remote timeout (attempt 2)",
    );
  });

  test("formatIpcError sanitizes strings, Error objects, and structured IpcError payloads", () => {
    expect(
      formatIpcError("\x1b[31m✗\x1b[0m \x1b[1mwrangler failed\x1b[0m"),
    ).toBe("✗ wrangler failed");

    expect(
      formatIpcError({
        code: "CLI_FAILED",
        message: "\x1b[31mUpload failed\x1b[0m",
        detail: "\x1b[41;31mMissing /.wrangler/cache\x1b[0m",
      }),
    ).toBe("Upload failed (Missing /.wrangler/cache)");

    expect(formatIpcError(new Error("\x1b[33mnetwork error\x1b[0m"))).toBe(
      "network error",
    );
    expect(formatIpcError(null)).toBe("Unknown error");
  });
});

describe("detected-only agent filtering, catalog splitting, and path shortening", () => {
  const sampleHarnesses: DetectedHarnessInfo[] = [
    {
      harness: "antigravity",
      displayName: "Antigravity",
      detected: true,
      enabled: true,
      dataDir: "/Users/jonty/.gemini/antigravity",
    },
    {
      harness: "claude-code",
      displayName: "Claude Code",
      detected: true,
      enabled: true,
      dataDir: "/Users/jonty/.claude/projects",
    },
    {
      harness: "kimi",
      displayName: "Kimi Code",
      detected: false,
      enabled: false,
      dataDir: "/Users/jonty/.kimi-code",
    },
    {
      harness: "cursor",
      displayName: "Cursor",
      detected: false,
      enabled: false,
      dataDir: "/Users/jonty/.cursor",
    },
  ];

  test("filterDetectedAgents hides uninstalled agents with zero sessions and keeps session-backed ones", () => {
    const onlyDetected = filterDetectedAgents(sampleHarnesses, {
      antigravity: 12,
      "claude-code": 0,
      kimi: 0,
    });
    expect(onlyDetected.map((a) => a.harness)).toEqual(["antigravity", "claude-code"]);

    const withSyncedSessions = filterDetectedAgents(sampleHarnesses, {
      kimi: 3,
      opencode: 2,
    });
    expect(withSyncedSessions.map((a) => a.harness)).toEqual([
      "antigravity",
      "claude-code",
      "kimi",
      "opencode",
    ]);
  });

  test("filterConnectedAgents excludes disabled agents even when older synced sessions exist", () => {
    const mixed: DetectedHarnessInfo[] = [
      ...sampleHarnesses,
      {
        harness: "codex",
        displayName: "Codex",
        detected: true,
        enabled: false,
        dataDir: "/Users/jonty/.codex",
      },
    ];
    const connected = filterConnectedAgents(mixed, {
      antigravity: 12,
      codex: 8,
      kimi: 4,
    });
    expect(connected.map((a) => a.harness)).toEqual(["antigravity", "claude-code"]);
  });

  test("splitDetectedByConnection cleanly separates connected vs disconnected detected agents", () => {
    const mixed: DetectedHarnessInfo[] = [
      ...sampleHarnesses,
      {
        harness: "codex",
        displayName: "Codex",
        detected: true,
        enabled: false,
        dataDir: "/Users/jonty/.codex",
      },
      {
        harness: "pi",
        displayName: "Pi",
        detected: true,
        enabled: false,
        dataDir: "/Users/jonty/.pi",
      },
    ];
    const { connected, disconnected } = splitDetectedByConnection(mixed, {
      antigravity: 10,
      codex: 5,
    });
    expect(connected.map((a) => a.harness)).toEqual(["antigravity", "claude-code"]);
    expect(disconnected.map((a) => a.harness)).toEqual(["codex", "pi"]);
  });

  test("splitCatalogAgents separates detected agents from remaining 34-agent supported catalog", () => {
    const { detected, otherSupported } = splitCatalogAgents(sampleHarnesses, {
      antigravity: 4,
    });

    expect(detected.map((a) => a.harness)).toEqual(["antigravity", "claude-code"]);
    expect(otherSupported.some((a) => a.harness === "antigravity")).toBe(false);
    expect(otherSupported.some((a) => a.harness === "claude-code")).toBe(false);
    expect(otherSupported.some((a) => a.harness === "manual")).toBe(false);
    expect(otherSupported.some((a) => a.harness === "opencode")).toBe(true);
    expect(otherSupported.some((a) => a.harness === "catpaw")).toBe(true);
    expect(otherSupported.some((a) => a.harness === "t3code")).toBe(true);
    expect(detected.length + otherSupported.length).toBe(34);
  });

  test("shortenHomePath collapses macOS, Linux, Windows, and humaHome-derived home prefixes to ~", () => {
    expect(shortenHomePath("/Users/jonty/.gemini/antigravity")).toBe(
      "~/.gemini/antigravity",
    );
    expect(shortenHomePath("/home/dev/.claude/projects")).toBe("~/.claude/projects");
    expect(shortenHomePath("C:\\Users\\alice\\.codex")).toBe("~\\.codex");
    expect(shortenHomePath("~/.pi/agent")).toBe("~/.pi/agent");
    expect(shortenHomePath("/custom/home/.opencode", "/custom/home/.huma")).toBe(
      "~/.opencode",
    );
    expect(shortenHomePath("/opt/shared/agent")).toBe("/opt/shared/agent");
    expect(shortenHomePath(null)).toBe("");
  });

  test("resolveAuditEntryHarness resolves Huma, legacy audit IDs, and all 35 agent slugs", () => {
    expect(resolveAuditEntryHarness("huma")).toBe("huma");
    expect(resolveAuditEntryHarness("huma-home")).toBe("huma");
    expect(resolveAuditEntryHarness("claude")).toBe("claude-code");
    expect(resolveAuditEntryHarness("gemini", "Antigravity / Gemini")).toBe("antigravity");
    expect(resolveAuditEntryHarness("gemini", "Gemini CLI")).toBe("gemini-cli");
    expect(resolveAuditEntryHarness("agy")).toBe("agy-cli");
    expect(resolveAuditEntryHarness("opencode")).toBe("opencode");
    expect(resolveAuditEntryHarness("openmausbot")).toBe("openmausbot");
    expect(resolveAuditEntryHarness("t3code")).toBe("t3code");
    expect(resolveAuditEntryHarness("t3")).toBe("t3code");
    expect(resolveAuditEntryHarness("t3-code")).toBe("t3code");
    expect(resolveAuditEntryHarness("unknown-dir")).toBeNull();
  });
});
