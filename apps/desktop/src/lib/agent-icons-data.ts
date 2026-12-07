import type { DetectedHarnessInfo, HarnessType } from "./types.ts";

export type AgentColorGroup =
  | "indigo"
  | "terracotta"
  | "emerald"
  | "blue"
  | "violet"
  | "amber"
  | "teal"
  | "sky"
  | "rose"
  | "slate";

export const AGENT_COLOR_GROUPS: readonly AgentColorGroup[] = [
  "indigo",
  "terracotta",
  "emerald",
  "blue",
  "violet",
  "amber",
  "teal",
  "sky",
  "rose",
  "slate",
] as const;

export type SvgPrimitive =
  | {
      tag: "path";
      d: string;
      fill?: "currentColor" | "none";
      fillOpacity?: number;
      stroke?: "currentColor" | "none";
      strokeWidth?: number;
    }
  | {
      tag: "circle";
      cx: number;
      cy: number;
      r: number;
      fill?: "currentColor" | "none";
      fillOpacity?: number;
      stroke?: "currentColor" | "none";
      strokeWidth?: number;
    }
  | {
      tag: "rect";
      x: number;
      y: number;
      width: number;
      height: number;
      rx?: number;
      fill?: "currentColor" | "none";
      fillOpacity?: number;
      stroke?: "currentColor" | "none";
      strokeWidth?: number;
    }
  | {
      tag: "line";
      x1: number;
      y1: number;
      x2: number;
      y2: number;
      strokeWidth?: number;
    }
  | {
      tag: "polyline";
      points: string;
      strokeWidth?: number;
    }
  | {
      tag: "polygon";
      points: string;
      fill?: "currentColor" | "none";
      fillOpacity?: number;
      stroke?: "currentColor" | "none";
      strokeWidth?: number;
    };

export interface AgentVisualSpec {
  id: HarnessType;
  displayName: string;
  group: AgentColorGroup;
  fgVar: string;
  softVar: string;
  /** Semantic icon geometry on a crisp 24x24 viewBox (zero gradients, zero dots). */
  elements: readonly SvgPrimitive[];
}

export const ALL_HARNESS_TYPES: readonly HarnessType[] = [
  "antigravity",
  "agy-cli",
  "claude-code",
  "claude-desktop",
  "codex",
  "gemini-cli",
  "kimi",
  "zcode",
  "pi",
  "pi-desktop",
  "omp",
  "stepcode",
  "raft",
  "cindy",
  "workbuddy",
  "workbuddy-ai",
  "codebuddy",
  "opencode",
  "cursor",
  "cline",
  "droid",
  "grok",
  "qoder",
  "qoder-cn",
  "dsh",
  "hermes",
  "devin",
  "minimax-code",
  "dim",
  "liveagent",
  "alma",
  "openmausbot",
  "catpaw",
  "t3code",
  "manual",
] as const;

function makeSpec(
  id: HarnessType,
  displayName: string,
  group: AgentColorGroup,
  elements: readonly SvgPrimitive[],
): AgentVisualSpec {
  return {
    id,
    displayName,
    group,
    fgVar: `var(--agent-${group}-fg)`,
    softVar: `var(--agent-${group}-soft)`,
    elements,
  };
}

/**
 * Harmonized brand & symbolic SVG registry for all 35 Huma agents.
 * Every mark is authored on a 24x24 grid with consistent optical weight so it
 * stays legible at 14px inline (bare) and 15px inside a 26x26 tinted emblem box.
 */
export const AGENT_VISUAL_REGISTRY: Record<HarnessType, AgentVisualSpec> = {
  // 1. Antigravity — ascending A-delta with levitating horizon arc
  antigravity: makeSpec("antigravity", "Antigravity", "indigo", [
    { tag: "path", d: "M5 19.5L12 4.2L19 19.5" },
    { tag: "path", d: "M8.3 14.8c2.2-1.4 5.2-1.4 7.4 0" },
    { tag: "path", d: "M10.4 10.6L12 7.2l1.6 3.4", strokeWidth: 1.5 },
  ]),

  // 2. agy-cli — compact ascending delta paired with CLI prompt
  "agy-cli": makeSpec("agy-cli", "agy-cli", "indigo", [
    { tag: "path", d: "M3.5 18L8 6.5L12.5 18" },
    { tag: "path", d: "M5.5 14.3h5" },
    { tag: "polyline", points: "15 10.2 18 13.2 15 16.2" },
    { tag: "line", x1: 18.2, y1: 18, x2: 21, y2: 18 },
  ]),

  // 3. Claude Code — Anthropic-inspired 8-ray radial starburst
  "claude-code": makeSpec("claude-code", "Claude Code", "terracotta", [
    { tag: "line", x1: 12, y1: 3.4, x2: 12, y2: 20.6, strokeWidth: 2 },
    { tag: "line", x1: 3.4, y1: 12, x2: 20.6, y2: 12, strokeWidth: 2 },
    { tag: "line", x1: 6.1, y1: 6.1, x2: 17.9, y2: 17.9, strokeWidth: 1.75 },
    { tag: "line", x1: 17.9, y1: 6.1, x2: 6.1, y2: 17.9, strokeWidth: 1.75 },
  ]),

  // 4. Claude Desktop — starburst framed inside a desktop window
  "claude-desktop": makeSpec("claude-desktop", "Claude Desktop", "terracotta", [
    { tag: "rect", x: 3.2, y: 4.2, width: 17.6, height: 15.6, rx: 3 },
    { tag: "line", x1: 12, y1: 8.2, x2: 12, y2: 15.8, strokeWidth: 1.75 },
    { tag: "line", x1: 8.2, y1: 12, x2: 15.8, y2: 12, strokeWidth: 1.75 },
    { tag: "line", x1: 9.4, y1: 9.4, x2: 14.6, y2: 14.6, strokeWidth: 1.55 },
    { tag: "line", x1: 14.6, y1: 9.4, x2: 9.4, y2: 14.6, strokeWidth: 1.55 },
  ]),

  // 5. Codex — OpenAI-inspired hexagonal knot
  codex: makeSpec("codex", "Codex", "emerald", [
    {
      tag: "polygon",
      points: "12,3.4 19.4,7.7 19.4,16.3 12,20.6 4.6,16.3 4.6,7.7",
    },
    { tag: "path", d: "M12 3.4v5.2l4.5 2.6 2.9-3.5", strokeWidth: 1.55 },
    { tag: "path", d: "M19.4 16.3l-4.5-2.6L10.4 16.3 12 20.6", strokeWidth: 1.55 },
    { tag: "path", d: "M4.6 7.7l4.5 2.6v5.2l-4.5.8", strokeWidth: 1.55 },
  ]),

  // 6. Gemini CLI — 4-point astroid sparkle
  "gemini-cli": makeSpec("gemini-cli", "Gemini CLI", "blue", [
    {
      tag: "path",
      d: "M12 3.2C12.9 8.5 15.5 11.1 20.8 12 15.5 12.9 12.9 15.5 12 20.8 11.1 15.5 8.5 12.9 3.2 12 8.5 11.1 11.1 8.5 12 3.2Z",
      fill: "currentColor",
      fillOpacity: 0.14,
      stroke: "currentColor",
    },
  ]),

  // 7. Kimi — crescent moon with small north-east guide star
  kimi: makeSpec("kimi", "Kimi Code", "violet", [
    {
      tag: "path",
      d: "M18.8 14.4A7.4 7.4 0 1 1 9.6 5.2a5.8 5.8 0 0 0 9.2 9.2Z",
      fill: "currentColor",
      fillOpacity: 0.12,
      stroke: "currentColor",
    },
    { tag: "path", d: "M16.8 5.4v3.2M15.2 7h3.2", strokeWidth: 1.5 },
  ]),

  // 8. ZCode — angular Z lightning bolt
  zcode: makeSpec("zcode", "ZCode", "violet", [
    { tag: "path", d: "M5.5 5.5h13l-8.6 6.5h6.6L5.5 18.5h13", strokeWidth: 1.95 },
  ]),

  // 9. Pi — clean mathematical π
  pi: makeSpec("pi", "Pi", "amber", [
    { tag: "path", d: "M4.5 7.4c3-1 12-1 15 0", strokeWidth: 1.95 },
    { tag: "path", d: "M9.2 7v11.6", strokeWidth: 1.95 },
    { tag: "path", d: "M15 7v9.1c0 1.5.9 2.4 2.4 2.1", strokeWidth: 1.95 },
  ]),

  // 10. Pi Desktop — framed π inside rounded desktop bezel
  "pi-desktop": makeSpec("pi-desktop", "Pi Desktop", "amber", [
    { tag: "rect", x: 3.2, y: 3.8, width: 17.6, height: 16.4, rx: 3 },
    { tag: "path", d: "M7.4 9.2h9.2", strokeWidth: 1.75 },
    { tag: "path", d: "M10.1 9.2v6.6", strokeWidth: 1.75 },
    { tag: "path", d: "M14.1 9.2v5.2c0 .9.6 1.4 1.5 1.3", strokeWidth: 1.75 },
  ]),

  // 11. oh-my-pi — π glyph paired with a top-right spark
  omp: makeSpec("omp", "oh-my-pi", "amber", [
    { tag: "path", d: "M3.8 8.8c2.4-.7 8.8-.7 11.2 0", strokeWidth: 1.85 },
    { tag: "path", d: "M7.5 8.5v10", strokeWidth: 1.85 },
    { tag: "path", d: "M12.4 8.5v7.8c0 1.2.7 2 1.9 1.8", strokeWidth: 1.85 },
    { tag: "path", d: "M18.4 4.2v4.6M16.1 6.5h4.6", strokeWidth: 1.65 },
  ]),

  // 12. StepCode — ascending terraced step-chevrons
  stepcode: makeSpec("stepcode", "StepCode", "blue", [
    { tag: "polyline", points: "4.2 17.8 7.8 14.2 4.2 10.6", strokeWidth: 1.85 },
    { tag: "polyline", points: "10.2 15.2 13.8 11.6 10.2 8", strokeWidth: 1.85 },
    { tag: "polyline", points: "16.2 12.6 19.8 9 16.2 5.4", strokeWidth: 1.85 },
  ]),

  // 13. Raft — parallel consensus raft beams bound by cross-rails
  raft: makeSpec("raft", "Raft", "teal", [
    { tag: "line", x1: 4.5, y1: 8, x2: 19.5, y2: 8, strokeWidth: 1.85 },
    { tag: "line", x1: 4.5, y1: 12, x2: 19.5, y2: 12, strokeWidth: 1.85 },
    { tag: "line", x1: 4.5, y1: 16, x2: 19.5, y2: 16, strokeWidth: 1.85 },
    { tag: "line", x1: 8.2, y1: 5.2, x2: 8.2, y2: 18.8, strokeWidth: 1.75 },
    { tag: "line", x1: 15.8, y1: 5.2, x2: 15.8, y2: 18.8, strokeWidth: 1.75 },
  ]),

  // 14. Cindy — refined open C-arc embracing a centered emblem node
  cindy: makeSpec("cindy", "Cindy", "rose", [
    { tag: "path", d: "M17.4 7.4a7 7 0 1 0 0 9.2", strokeWidth: 2 },
    { tag: "path", d: "M14.8 10.4L17.2 12l-2.4 1.6", strokeWidth: 1.75 },
    { tag: "line", x1: 17.4, y1: 12, x2: 19.8, y2: 12, strokeWidth: 1.75 },
  ]),

  // 15. WorkBuddy — friendly dual companion mark
  workbuddy: makeSpec("workbuddy", "WorkBuddy", "teal", [
    { tag: "circle", cx: 9.2, cy: 8.6, r: 2.7 },
    { tag: "circle", cx: 16.1, cy: 9.8, r: 2.1 },
    { tag: "path", d: "M4.2 18.6c.7-3 2.7-4.6 5-4.6s4.3 1.6 5 4.6" },
    { tag: "path", d: "M15 14.4c2 .3 3.7 1.6 4.4 4.2" },
  ]),

  // 16. WorkBuddy AI — companion mark elevated with a top-right AI spark
  "workbuddy-ai": makeSpec("workbuddy-ai", "WorkBuddy AI", "teal", [
    { tag: "circle", cx: 9.6, cy: 9.2, r: 2.8 },
    { tag: "path", d: "M4.4 18.8c.8-3.1 2.9-4.7 5.2-4.7s4.4 1.6 5.2 4.7" },
    { tag: "path", d: "M18.2 4.6v4.8M15.8 7h4.8", strokeWidth: 1.65 },
  ]),

  // 17. CodeBuddy — code brackets framing a friendly buddy smile
  codebuddy: makeSpec("codebuddy", "CodeBuddy", "emerald", [
    { tag: "polyline", points: "6.8 7.4 3.4 12 6.8 16.6", strokeWidth: 1.85 },
    { tag: "polyline", points: "17.2 7.4 20.6 12 17.2 16.6", strokeWidth: 1.85 },
    { tag: "circle", cx: 10.1, cy: 10.2, r: 0.95, fill: "currentColor", stroke: "none" },
    { tag: "circle", cx: 13.9, cy: 10.2, r: 0.95, fill: "currentColor", stroke: "none" },
    { tag: "path", d: "M9.4 14.1c1.4 1.3 3.8 1.3 5.2 0", strokeWidth: 1.7 },
  ]),

  // 18. OpenCode — architectural code brackets with inner open frame
  opencode: makeSpec("opencode", "OpenCode", "teal", [
    { tag: "polyline", points: "8.2 6.2 3.6 12 8.2 17.8", strokeWidth: 1.9 },
    { tag: "polyline", points: "15.8 6.2 20.4 12 15.8 17.8", strokeWidth: 1.9 },
    { tag: "line", x1: 13.6, y1: 5.8, x2: 10.4, y2: 18.2, strokeWidth: 1.8 },
  ]),

  // 19. Cursor — 3D isometric pointer cube
  cursor: makeSpec("cursor", "Cursor", "slate", [
    {
      tag: "polygon",
      points: "12,3.2 19.6,7.6 19.6,16.4 12,20.8 4.4,16.4 4.4,7.6",
    },
    {
      tag: "polygon",
      points: "12,3.2 19.6,7.6 12,12 4.4,7.6",
      fill: "currentColor",
      fillOpacity: 0.16,
      stroke: "currentColor",
      strokeWidth: 1.4,
    },
    { tag: "line", x1: 12, y1: 12, x2: 12, y2: 20.8, strokeWidth: 1.6 },
  ]),

  // 20. Cline — split-terminal pane with prompt and right spark
  cline: makeSpec("cline", "Cline", "sky", [
    { tag: "rect", x: 3.2, y: 4.5, width: 17.6, height: 15, rx: 2.8 },
    { tag: "line", x1: 12, y1: 4.5, x2: 12, y2: 19.5, strokeWidth: 1.55 },
    { tag: "polyline", points: "6 9.8 8.6 12 6 14.2", strokeWidth: 1.7 },
    { tag: "path", d: "M16.4 9.2v5.6M13.6 12h5.6", strokeWidth: 1.65 },
  ]),

  // 21. Droid — geometric visor bot head
  droid: makeSpec("droid", "Droid", "terracotta", [
    { tag: "rect", x: 4, y: 7, width: 16, height: 12.2, rx: 3.2 },
    { tag: "line", x1: 12, y1: 7, x2: 12, y2: 4.2, strokeWidth: 1.75 },
    { tag: "circle", cx: 12, cy: 3.8, r: 1, fill: "currentColor", stroke: "none" },
    {
      tag: "rect",
      x: 7.2,
      y: 10.6,
      width: 9.6,
      height: 4.4,
      rx: 1.7,
      fill: "currentColor",
      fillOpacity: 0.14,
      stroke: "currentColor",
      strokeWidth: 1.55,
    },
  ]),

  // 22. Grok Build — bold diagonal slash cutting through an orbital ring
  grok: makeSpec("grok", "Grok Build", "slate", [
    { tag: "path", d: "M18 10.4a6.5 6.5 0 1 1-3.6-4.5", strokeWidth: 1.9 },
    { tag: "line", x1: 4.5, y1: 19.5, x2: 19.5, y2: 4.5, strokeWidth: 2 },
  ]),

  // 23. Qoder — geometric Q-ring with bracket tail
  qoder: makeSpec("qoder", "Qoder", "violet", [
    { tag: "circle", cx: 11.2, cy: 11.2, r: 6.4, strokeWidth: 1.85 },
    { tag: "line", x1: 15.8, y1: 15.8, x2: 19.8, y2: 19.8, strokeWidth: 2 },
    { tag: "polyline", points: "10 9.1 8 11.2 10 13.3", strokeWidth: 1.6 },
    { tag: "polyline", points: "12.6 9.1 14.6 11.2 12.6 13.3", strokeWidth: 1.6 },
  ]),

  // 24. Qoder CN — Q-ring with twin-chevron CN tail
  "qoder-cn": makeSpec("qoder-cn", "Qoder CN", "violet", [
    { tag: "circle", cx: 10.8, cy: 11, r: 6.2, strokeWidth: 1.85 },
    { tag: "line", x1: 15.2, y1: 15.4, x2: 19.4, y2: 19.6, strokeWidth: 1.95 },
    { tag: "path", d: "M8.8 11h4", strokeWidth: 1.65 },
    { tag: "polyline", points: "17.8 5.2 20.4 7.8 17.8 10.4", strokeWidth: 1.6 },
  ]),

  // 25. DeepSeek Harness — minimalist whale crest over calm ocean wave
  dsh: makeSpec("dsh", "DeepSeek Harness", "blue", [
    {
      tag: "path",
      d: "M6.5 14.2c.5-4.2 3.3-7 7-7 2.7 0 4.7 1.4 5.7 3.6-1.7.4-2.9 1.6-3.3 3.4",
      fill: "currentColor",
      fillOpacity: 0.12,
      stroke: "currentColor",
    },
    { tag: "circle", cx: 12.4, cy: 10.4, r: 1, fill: "currentColor", stroke: "none" },
    { tag: "path", d: "M3.6 17.4c2.1-1.3 4.1-1.3 6.2 0s4.1 1.3 6.2 0c1.4-.8 2.8-1.1 4.4-.7" },
  ]),

  // 26. Hermes Agent — classical winged-H
  hermes: makeSpec("hermes", "Hermes Agent", "sky", [
    { tag: "line", x1: 8.2, y1: 6.2, x2: 8.2, y2: 18.2, strokeWidth: 1.9 },
    { tag: "line", x1: 15.8, y1: 6.2, x2: 15.8, y2: 18.2, strokeWidth: 1.9 },
    { tag: "line", x1: 8.2, y1: 12.2, x2: 15.8, y2: 12.2, strokeWidth: 1.85 },
    { tag: "path", d: "M8.2 8.4L3.6 5.6M8.2 11.4L4.4 9.6", strokeWidth: 1.6 },
    { tag: "path", d: "M15.8 8.4l4.6-2.8M15.8 11.4l3.8-1.8", strokeWidth: 1.6 },
  ]),

  // 27. Devin — architectural D outline with internal circuit trace
  devin: makeSpec("devin", "Devin", "indigo", [
    { tag: "path", d: "M6 5h5.2a7 7 0 0 1 0 14H6V5Z", strokeWidth: 1.85 },
    { tag: "line", x1: 6, y1: 12, x2: 10.4, y2: 12, strokeWidth: 1.7 },
    { tag: "circle", cx: 12.6, cy: 12, r: 1.8, strokeWidth: 1.7 },
  ]),

  // 28. MiniMax Code — flowing harmonic wave-M
  "minimax-code": makeSpec("minimax-code", "MiniMax Code", "rose", [
    {
      tag: "path",
      d: "M4 17.2V8.6c0-1.6 2-2.2 3-.9l5 6.3 5-6.3c1-1.3 3-.7 3 .9v8.6",
      strokeWidth: 1.9,
    },
    { tag: "path", d: "M7.6 17.6c1.5-1.3 2.9-1.3 4.4 0s2.9 1.3 4.4 0", strokeWidth: 1.55 },
  ]),

  // 29. Dim — crisp faceted diamond
  dim: makeSpec("dim", "Dim", "sky", [
    {
      tag: "polygon",
      points: "12,3.4 20.2,12 12,20.6 3.8,12",
      fill: "currentColor",
      fillOpacity: 0.12,
      stroke: "currentColor",
    },
    { tag: "line", x1: 3.8, y1: 12, x2: 20.2, y2: 12, strokeWidth: 1.45 },
    { tag: "polyline", points: "12 3.4 15.2 12 12 20.6", strokeWidth: 1.45 },
  ]),

  // 30. LiveAgent — crisp live signal waveform terminating in an active pulse node
  liveagent: makeSpec("liveagent", "LiveAgent", "emerald", [
    { tag: "polyline", points: "3.4 12 6.8 12 9 7.2 12.1 16.8 14.3 12 16.6 12", strokeWidth: 1.85 },
    {
      tag: "circle",
      cx: 18.8,
      cy: 12,
      r: 2,
      fill: "currentColor",
      fillOpacity: 0.2,
      stroke: "currentColor",
      strokeWidth: 1.75,
    },
  ]),

  // 31. Alma — balanced four-petal blossom mark
  alma: makeSpec("alma", "Alma", "rose", [
    {
      tag: "path",
      d: "M12 4.2c2.1 0 3.1 2.2 2.1 4.6 2.4-1 4.7 0 4.7 2.1s-2.3 3.1-4.7 2.1c1 2.4 0 4.8-2.1 4.8s-3.1-2.4-2.1-4.8c-2.4 1-4.7 0-4.7-2.1s2.3-3.1 4.7-2.1c-1-2.4 0-4.6 2.1-4.6Z",
      fill: "currentColor",
      fillOpacity: 0.14,
      stroke: "currentColor",
      strokeWidth: 1.75,
    },
  ]),

  // 32. OpenMausBot — minimalist geometric mouse head + sensor node
  openmausbot: makeSpec("openmausbot", "OpenMausBot", "rose", [
    { tag: "circle", cx: 7.4, cy: 7.4, r: 2.6, strokeWidth: 1.75 },
    { tag: "circle", cx: 16.6, cy: 7.4, r: 2.6, strokeWidth: 1.75 },
    { tag: "path", d: "M6.6 10.6c-.4 3.6 1.8 7 5.4 8.6 3.6-1.6 5.8-5 5.4-8.6", strokeWidth: 1.8 },
    { tag: "circle", cx: 12, cy: 13.4, r: 1.15, fill: "currentColor", stroke: "none" },
  ]),

  // 33. CatPaw — clean three-toe cat paw print
  catpaw: makeSpec("catpaw", "CatPaw", "amber", [
    { tag: "circle", cx: 7.1, cy: 9.2, r: 1.65, strokeWidth: 1.7 },
    { tag: "circle", cx: 12, cy: 6.6, r: 1.75, strokeWidth: 1.7 },
    { tag: "circle", cx: 16.9, cy: 9.2, r: 1.65, strokeWidth: 1.7 },
    {
      tag: "path",
      d: "M7.6 15.8c0-2.2 2-3.8 4.4-3.8s4.4 1.6 4.4 3.8c0 1.7-1.2 2.8-2.6 2.8-.8 0-1.3-.3-1.8-.3s-1 .3-1.8.3c-1.4 0-2.6-1.1-2.6-2.8Z",
      fill: "currentColor",
      fillOpacity: 0.15,
      stroke: "currentColor",
      strokeWidth: 1.75,
    },
  ]),

  // 34. T3 Code — bold geometric T3 monogram
  t3code: makeSpec("t3code", "T3 Code", "slate", [
    { tag: "line", x1: 3.2, y1: 6.4, x2: 11, y2: 6.4, strokeWidth: 2 },
    { tag: "line", x1: 7.1, y1: 6.4, x2: 7.1, y2: 18, strokeWidth: 2 },
    {
      tag: "path",
      d: "M13.2 6.4h7.2l-3.8 4.4h1.1a3.4 3.4 0 1 1-4.8 4.9",
      strokeWidth: 2,
    },
  ]),

  // 35. Manual — crisp stylus / note glyph
  manual: makeSpec("manual", "Manual", "slate", [
    { tag: "path", d: "M14.6 4.8l4.6 4.6-9.8 9.8H4.8v-4.6l9.8-9.8Z", strokeWidth: 1.8 },
    { tag: "line", x1: 12.6, y1: 6.8, x2: 17.2, y2: 11.4, strokeWidth: 1.6 },
    { tag: "line", x1: 14, y1: 19.2, x2: 19.6, y2: 19.2, strokeWidth: 1.75 },
  ]),
};

export function getAgentVisual(harness: string): AgentVisualSpec {
  return (
    AGENT_VISUAL_REGISTRY[harness as HarnessType] ?? {
      ...AGENT_VISUAL_REGISTRY.manual,
      displayName: harness || "Manual",
    }
  );
}

/**
 * Shortens an absolute local filesystem path by collapsing the user's home prefix
 * (`/Users/<user>`, `/home/<user>`, `C:\Users\<user>`, or parent of `humaHome`) into `~`.
 */
export function shortenHomePath(
  rawPath: string | null | undefined,
  humaHome?: string | null,
): string {
  if (!rawPath) return "";
  const trimmed = rawPath.trim();
  if (!trimmed || trimmed.startsWith("~")) return trimmed;

  if (humaHome && !humaHome.startsWith("~")) {
    const normalizedHuma = humaHome.replace(/[\\/]+$/, "");
    const match = normalizedHuma.match(/^(.*)[\\/]\.huma$/i);
    if (match && match[1]) {
      const homePrefix = match[1];
      if (trimmed === homePrefix) return "~";
      if (
        trimmed.startsWith(`${homePrefix}/`) ||
        trimmed.startsWith(`${homePrefix}\\`)
      ) {
        return `~${trimmed.slice(homePrefix.length)}`;
      }
      // Case-insensitive match for Windows drive letters
      if (
        /^[A-Za-z]:[\\/]/.test(homePrefix) &&
        trimmed.toLowerCase().startsWith(homePrefix.toLowerCase()) &&
        (trimmed.length === homePrefix.length ||
          trimmed[homePrefix.length] === "/" ||
          trimmed[homePrefix.length] === "\\")
      ) {
        return `~${trimmed.slice(homePrefix.length)}`;
      }
    }
  }

  // Standard macOS / Linux / Windows home prefixes
  const unixMatch = trimmed.match(/^\/(?:Users|home)\/[^/]+(?=\/|$)/);
  if (unixMatch) {
    return `~${trimmed.slice(unixMatch[0].length)}`;
  }

  const winMatch = trimmed.match(/^[A-Za-z]:[\\/]Users[\\/][^\\/]+(?=[\\/]|$)/i);
  if (winMatch) {
    return `~${trimmed.slice(winMatch[0].length)}`;
  }

  return trimmed;
}

/**
 * Returns ONLY agents actually detected on this machine OR owning at least 1 synced session.
 * Never returns uninstalled agents with zero sessions.
 */
export function filterDetectedAgents(
  harnesses: ReadonlyArray<DetectedHarnessInfo>,
  sessionCounts: Readonly<Record<string, number>> = {},
): DetectedHarnessInfo[] {
  const seen = new Set<HarnessType>();
  const out: DetectedHarnessInfo[] = [];

  for (const agent of harnesses) {
    const count = sessionCounts[agent.harness] ?? 0;
    if (agent.detected || count > 0) {
      seen.add(agent.harness);
      out.push(agent);
    }
  }

  // Also include any agent present in synced sessions even if not in detect_harnesses list
  for (const [slug, count] of Object.entries(sessionCounts)) {
    if (count > 0 && !seen.has(slug as HarnessType)) {
      const harness = slug as HarnessType;
      const spec = getAgentVisual(harness);
      seen.add(harness);
      out.push({
        harness,
        displayName: spec.displayName,
        detected: false,
        enabled: true,
        dataDir: null,
      });
    }
  }

  return out;
}

/**
 * Returns ONLY connected agents (`enabled === true`) among detected / session-backed
 * agents. An agent explicitly toggled OFF (`enabled === false`) is excluded even if
 * older synced sessions exist.
 */
export function filterConnectedAgents(
  harnesses: ReadonlyArray<DetectedHarnessInfo>,
  sessionCounts: Readonly<Record<string, number>> = {},
): DetectedHarnessInfo[] {
  return filterDetectedAgents(harnesses, sessionCounts).filter((agent) => agent.enabled);
}

/**
 * Splits detected / session-backed agents into Connected (`enabled === true`) and
 * Not Connected (`enabled === false`) tiers for the Magpie-style Agents manager.
 */
export function splitDetectedByConnection(
  harnesses: ReadonlyArray<DetectedHarnessInfo>,
  sessionCounts: Readonly<Record<string, number>> = {},
): {
  connected: DetectedHarnessInfo[];
  disconnected: DetectedHarnessInfo[];
} {
  const detected = filterDetectedAgents(harnesses, sessionCounts);
  const connected: DetectedHarnessInfo[] = [];
  const disconnected: DetectedHarnessInfo[] = [];
  for (const agent of detected) {
    if (agent.enabled) {
      connected.push(agent);
    } else {
      disconnected.push(agent);
    }
  }
  return { connected, disconnected };
}

/**
 * Splits agents for Settings › Agents into:
 * - `detected`: installed/detected on this machine (or with existing synced sessions)
 * - `otherSupported`: full remaining catalog of supported session-backed agents (collapsed by default)
 */
export function splitCatalogAgents(
  harnesses: ReadonlyArray<DetectedHarnessInfo>,
  sessionCounts: Readonly<Record<string, number>> = {},
): {
  detected: DetectedHarnessInfo[];
  otherSupported: DetectedHarnessInfo[];
} {
  const detected = filterDetectedAgents(harnesses, sessionCounts);
  const detectedSet = new Set<HarnessType>(detected.map((a) => a.harness));
  const bySlug = new Map<HarnessType, DetectedHarnessInfo>(
    harnesses.map((a) => [a.harness, a]),
  );

  const otherSupported: DetectedHarnessInfo[] = [];
  for (const slug of ALL_HARNESS_TYPES) {
    if (slug === "manual" || detectedSet.has(slug)) continue;
    const existing = bySlug.get(slug);
    if (existing) {
      otherSupported.push(existing);
    } else {
      const spec = AGENT_VISUAL_REGISTRY[slug];
      otherSupported.push({
        harness: slug,
        displayName: spec.displayName,
        detected: false,
        enabled: false,
        dataDir: null,
      });
    }
  }

  return { detected, otherSupported };
}

/**
 * Splits connected agents for the Overview card into:
 * - `visibleAgents`: active agents (`sessions > 0`) sorted descending up to `maxVisible`
 *   (default 6, matching the 6-row Recent Activity list). When ALL connected agents have
 *   0 sessions, displays up to `Math.min(maxVisible, 4)` rows.
 * - `collapsedAgents`: all remaining less-used / 0-session connected agents behind the toggle.
 */
export function splitOverviewAgents(
  agents: ReadonlyArray<DetectedHarnessInfo>,
  sessionCounts: Readonly<Record<string, number>> = {},
  maxVisible = 6,
): {
  visibleAgents: DetectedHarnessInfo[];
  collapsedAgents: DetectedHarnessInfo[];
} {
  const limit = Math.max(0, Math.floor(maxVisible));
  const sorted = [...agents].sort(
    (a, b) => (sessionCounts[b.harness] ?? 0) - (sessionCounts[a.harness] ?? 0),
  );

  const activeAgents = sorted.filter((agent) => (sessionCounts[agent.harness] ?? 0) > 0);
  if (activeAgents.length === 0) {
    const zeroLimit = Math.min(limit, 4);
    return {
      visibleAgents: sorted.slice(0, zeroLimit),
      collapsedAgents: sorted.slice(zeroLimit),
    };
  }

  const zeroAgents = sorted.filter((agent) => (sessionCounts[agent.harness] ?? 0) <= 0);
  return {
    visibleAgents: activeAgents.slice(0, limit),
    collapsedAgents: [...activeAgents.slice(limit), ...zeroAgents],
  };
}

/**
 * Maps a `DirectoryAccessEntry.id` (from Rust `permissions.rs`) to its visual identity
 * so Settings › Permissions renders crisp brand icons beside every agent directory.
 */
export function resolveAuditEntryHarness(
  id: string,
  label = "",
): HarnessType | "huma" | null {
  const norm = id.trim().toLowerCase();
  if (norm === "huma" || norm === "huma-home") return "huma";
  if (norm in AGENT_VISUAL_REGISTRY) return norm as HarnessType;
  if (norm === "claude") return "claude-code";
  if (norm === "agy") return "agy-cli";
  if (norm === "t3" || norm === "t3-code") return "t3code";
  if (norm === "gemini") {
    return label.toLowerCase().includes("antigravity") ? "antigravity" : "gemini-cli";
  }
  return null;
}
