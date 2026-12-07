/**
 * Static Vite asset registry for authentic official AI coding agent brand icons.
 * Sourced from MIT-licensed `yetone/magpie` (`internal/gui/assets/icons/`) and
 * `pingdotgg/t3code`, bundled offline inside `apps/desktop/src/assets/agent-icons/`.
 *
 * Kept strictly inside `components/` (never imported by `lib/`) so clean-runner
 * `bun test apps/desktop/src/lib/__tests__` runs without Vite/node_modules.
 */

import almaPng from "../assets/agent-icons/alma.png";
import antigravityColorSvg from "../assets/agent-icons/antigravity-color.svg";
import catpawPng from "../assets/agent-icons/catpaw.png";
import cindyPng from "../assets/agent-icons/cindy.png";
import claudeColorSvg from "../assets/agent-icons/claude-color.svg";
import claudecodeColorSvg from "../assets/agent-icons/claudecode-color.svg";
import clineSvg from "../assets/agent-icons/cline.svg";
import codebuddyColorSvg from "../assets/agent-icons/codebuddy-color.svg";
import codexColorSvg from "../assets/agent-icons/codex-color.svg";
import cursorSvg from "../assets/agent-icons/cursor.svg";
import deepseekColorSvg from "../assets/agent-icons/deepseek-color.svg";
import devinSvg from "../assets/agent-icons/devin.svg";
import dimColorSvg from "../assets/agent-icons/dim-color.svg";
import factorySvg from "../assets/agent-icons/factory.svg";
import geminicliColorSvg from "../assets/agent-icons/geminicli-color.svg";
import grokSvg from "../assets/agent-icons/grok.svg";
import hermesSvg from "../assets/agent-icons/hermes.svg";
import kimiSvg from "../assets/agent-icons/kimi.svg";
import liveagentColorSvg from "../assets/agent-icons/liveagent-color.svg";
import minimaxColorSvg from "../assets/agent-icons/minimax-color.svg";
import ompSvg from "../assets/agent-icons/omp.svg";
import opencodeSvg from "../assets/agent-icons/opencode.svg";
import openmausbotColorSvg from "../assets/agent-icons/openmausbot-color.svg";
import piDesktopPng from "../assets/agent-icons/pi-desktop.png";
import piSvg from "../assets/agent-icons/pi.svg";
import qoderSvg from "../assets/agent-icons/qoder.svg";
import stepfunSvg from "../assets/agent-icons/stepfun-color.svg";
import t3codePng from "../assets/agent-icons/t3code.png";
import workbuddyColorSvg from "../assets/agent-icons/workbuddy-color.svg";
import zcodePng from "../assets/agent-icons/zcode.png";

export type BundledIconKind = "color" | "mask" | "raster";

export interface BundledAgentIconAsset {
  src: string;
  kind: BundledIconKind;
}

/**
 * - `"color"`: authentic multicolor brand SVG rendered via bare `<img>` (isolates
 *   internal `<linearGradient id>` defs cleanly across multiple instances).
 * - `"mask"`: authentic monochrome brand SVG rendered via CSS `mask-image` +
 *   `background-color: currentColor` so it adapts cleanly between Light (`#111214`)
 *   and Dark (`#f3f4f6`) themes.
 * - `"raster"`: authentic opaque PNG rendered via `<img>` with crisp rounded corners.
 */
export const BUNDLED_AGENT_ICONS: Readonly<Record<string, BundledAgentIconAsset>> = {
  antigravity: { src: antigravityColorSvg, kind: "color" },
  "agy-cli": { src: antigravityColorSvg, kind: "color" },
  "antigravity-cli": { src: antigravityColorSvg, kind: "color" },
  "claude-code": { src: claudecodeColorSvg, kind: "color" },
  "claude-desktop": { src: claudeColorSvg, kind: "color" },
  codex: { src: codexColorSvg, kind: "color" },
  "gemini-cli": { src: geminicliColorSvg, kind: "color" },
  kimi: { src: kimiSvg, kind: "mask" },
  "kimi-cli": { src: kimiSvg, kind: "mask" },
  zcode: { src: zcodePng, kind: "raster" },
  pi: { src: piSvg, kind: "mask" },
  "pi-desktop": { src: piDesktopPng, kind: "raster" },
  workbuddy: { src: workbuddyColorSvg, kind: "color" },
  "workbuddy-ai": { src: workbuddyColorSvg, kind: "color" },
  codebuddy: { src: codebuddyColorSvg, kind: "color" },
  qoder: { src: qoderSvg, kind: "mask" },
  "qoder-cn": { src: qoderSvg, kind: "mask" },
  omp: { src: ompSvg, kind: "mask" },
  // stepfun-color.svg uses solid #000 fill; render via currentColor mask so it stays crisp on Dark
  stepcode: { src: stepfunSvg, kind: "mask" },
  cindy: { src: cindyPng, kind: "raster" },
  opencode: { src: opencodeSvg, kind: "mask" },
  cursor: { src: cursorSvg, kind: "mask" },
  cline: { src: clineSvg, kind: "mask" },
  droid: { src: factorySvg, kind: "mask" },
  grok: { src: grokSvg, kind: "mask" },
  dsh: { src: deepseekColorSvg, kind: "color" },
  hermes: { src: hermesSvg, kind: "mask" },
  devin: { src: devinSvg, kind: "mask" },
  "minimax-code": { src: minimaxColorSvg, kind: "color" },
  dim: { src: dimColorSvg, kind: "color" },
  liveagent: { src: liveagentColorSvg, kind: "color" },
  alma: { src: almaPng, kind: "raster" },
  openmausbot: { src: openmausbotColorSvg, kind: "color" },
  catpaw: { src: catpawPng, kind: "raster" },
  t3code: { src: t3codePng, kind: "raster" },
  "t3-code": { src: t3codePng, kind: "raster" },
};
