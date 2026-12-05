import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const SRC_ROOT = resolve(import.meta.dir, "../..");
const TAURI_SRC_ROOT = resolve(import.meta.dir, "../../../src-tauri/src");

const REQUIRED_GLASS_TOKENS = [
  "--glass-canvas-fallback",
  "--glass-canvas-vibrancy",
  "--glass-sidebar",
  "--glass-sheet",
  "--glass-pane",
  "--glass-recessed",
  "--glass-tint-subtle",
  "--glass-control",
  "--glass-control-hover",
  "--glass-active-lens",
  "--glass-hover-wash",
  "--glass-floating",
  "--glass-rim",
  "--glass-rim-outer",
  "--glass-specular",
  "--glass-hairline",
  "--glass-shadow-sheet",
  "--glass-shadow-lens",
  "--glass-shadow-float",
  "--dag-node-hollow",
] as const;

function parseCustomProps(block: string): Record<string, string> {
  const out: Record<string, string> = {};
  const re = /(--[a-z0-9-]+)\s*:\s*([^;]+);/g;
  for (const m of block.matchAll(re)) {
    out[m[1]] = m[2].replace(/\s+/g, " ").trim();
  }
  return out;
}

function extractCssRule(css: string, selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const re = new RegExp(`(?:^|\\n)\\s*${escaped}\\s*\\{([^}]+)\\}`);
  return re.exec(css)?.[1] ?? "";
}

describe("Liquid Glass token parity (Light, Explicit Dark & System Dark)", () => {
  test("tokens.css preserves exact 3-block split and defines all --glass-* tokens with 100% dark/system parity", () => {
    const tokensCss = readFileSync(resolve(SRC_ROOT, "styles/tokens.css"), "utf8");

    // Must not break agent-icon.test.ts 2-part split guards
    const darkSplit = tokensCss.split(':root[data-theme="dark"]');
    expect(darkSplit.length).toBe(2);
    const lightBlock = darkSplit[0];

    const mediaSplit = darkSplit[1].split("@media (prefers-color-scheme: dark)");
    expect(mediaSplit.length).toBe(2);
    const explicitDarkBlock = mediaSplit[0];
    const systemDarkBlock = mediaSplit[1];

    // Native vibrancy rules belong in app.css, never tokens.css
    expect(tokensCss).not.toContain("native-vibrancy");

    const lightProps = parseCustomProps(lightBlock);
    const darkProps = parseCustomProps(explicitDarkBlock);
    const systemDarkProps = parseCustomProps(systemDarkBlock);

    for (const token of REQUIRED_GLASS_TOKENS) {
      expect(lightProps[token]).toBeDefined();
      expect(darkProps[token]).toBeDefined();
      expect(systemDarkProps[token]).toBeDefined();
      expect(systemDarkProps[token]).toBe(darkProps[token]);
      expect(lightProps[token]).not.toBe(darkProps[token]);
    }
  });
});

describe("Liquid Glass Menubar Popover ('bar') fusion contracts", () => {
  const popoverCss = readFileSync(resolve(SRC_ROOT, "styles/popover.css"), "utf8");
  const concaveShellTsx = readFileSync(resolve(SRC_ROOT, "popover/ConcaveShell.tsx"), "utf8");

  test("dissolves .pop-sync-card and .pop-heatmap-card into one continuous pane with fading optical hairline & capsule rail", () => {
    const syncCard = extractCssRule(popoverCss, ".pop-sync-card");
    expect(syncCard).toContain("background: transparent;");
    expect(syncCard).toContain("border: none;");
    expect(syncCard).toContain("box-shadow: none;");

    const heatmapCard = extractCssRule(popoverCss, ".pop-heatmap-card");
    expect(heatmapCard).toContain("background: transparent;");
    expect(heatmapCard).toContain("border: none;");
    expect(heatmapCard).toContain("box-shadow: none;");

    const heatmapDivider = extractCssRule(popoverCss, ".pop-heatmap-card::before");
    expect(heatmapDivider).toContain("linear-gradient");
    expect(heatmapDivider).toContain("var(--pop-glass-hairline)");

    const footerDivider = extractCssRule(popoverCss, ".pop-footer::before");
    expect(footerDivider).toContain("linear-gradient");
    expect(footerDivider).toContain("var(--pop-glass-hairline)");

    const modesRail = extractCssRule(popoverCss, ".pop-heatmap-modes");
    expect(modesRail).toContain("border-radius: 999px;");
    expect(modesRail).toContain("background: var(--pop-glass-track);");

    const floatingShell = extractCssRule(popoverCss, ".popover-shell.is-floating");
    expect(floatingShell).toContain("backdrop-filter:");
  });

  test("ConcaveShell adds optical liquid sheen & open inner specular rim without any top seam or drop-shadow filter", () => {
    expect(concaveShellTsx).toContain("sheenGradId");
    expect(concaveShellTsx).toContain("innerSheenPath");
    expect(concaveShellTsx).toContain("innerSheenGradId");
    expect(concaveShellTsx).toContain("--pop-shell-sheen");

    const svgRule = extractCssRule(popoverCss, ".pop-shell-svg");
    expect(svgRule).not.toContain("drop-shadow");
    expect(svgRule).not.toContain("filter:");
  });
});

describe("Liquid Glass Main Desktop GUI ('gui'), Vibrancy Scoping, Performance & Accessibility", () => {
  const appCss = readFileSync(resolve(SRC_ROOT, "styles/app.css"), "utf8");
  const popoverCss = readFileSync(resolve(SRC_ROOT, "styles/popover.css"), "utf8");
  const mainTsx = readFileSync(resolve(SRC_ROOT, "main.tsx"), "utf8");
  const appTsx = readFileSync(resolve(SRC_ROOT, "App.tsx"), "utf8");
  const sessionsTsx = readFileSync(resolve(SRC_ROOT, "views/SessionsView.tsx"), "utf8");
  const historyTsx = readFileSync(resolve(SRC_ROOT, "views/HistoryView.tsx"), "utf8");
  const libRs = readFileSync(resolve(TAURI_SRC_ROOT, "lib.rs"), "utf8");
  const trayRs = readFileSync(resolve(TAURI_SRC_ROOT, "tray.rs"), "utf8");

  test("scopes transparent native vibrancy strictly to html.native-vibrancy:not(.popover-mode) with opaque non-macOS fallback", () => {
    const shellRule = extractCssRule(appCss, ".app-shell");
    expect(shellRule).toContain("background: var(--glass-canvas-fallback);");

    const nativeShellRule = extractCssRule(appCss, "html.native-vibrancy:not(.popover-mode) .app-shell");
    expect(nativeShellRule).toContain("background: var(--glass-canvas-vibrancy);");

    expect(appCss).toContain("html.native-vibrancy:not(.popover-mode)");
    expect(extractCssRule(appCss, ".main-column")).toContain("background: transparent;");
    expect(extractCssRule(appCss, ".workspace")).toContain("background: transparent;");
    expect(extractCssRule(appCss, ".topbar")).toContain("background: transparent;");

    const sidebarRule = extractCssRule(appCss, ".sidebar");
    expect(sidebarRule).toContain("background: var(--glass-sidebar);");
    expect(sidebarRule).toContain("backdrop-filter:");

    expect(mainTsx).toContain("native-vibrancy");
    expect(mainTsx).toContain("isTauriRuntime()");
    expect(appTsx).toContain("humaApi.setPopoverAppearance(theme)");
  });

  test("fuses Overview hero grid into one continuous glass sheet and flattens detail/remote box-in-box nesting", () => {
    const heroGrid = extractCssRule(appCss, ".overview-hero-grid");
    expect(heroGrid).toContain("minmax(0, 1fr) minmax(248px, 288px)");
    expect(heroGrid).toContain("gap: 0;");
    expect(heroGrid).toContain("background: var(--glass-sheet);");
    expect(heroGrid).toContain("backdrop-filter:");

    const heroCard = extractCssRule(appCss, ".bento-hero-card");
    expect(heroCard).toContain("background: transparent;");
    expect(heroCard).toContain("border: none;");

    const kpiCard = extractCssRule(appCss, ".bento-kpi-card");
    expect(kpiCard).toContain("background: transparent;");
    expect(kpiCard).toContain("border: none;");
    expect(kpiCard).toContain("min-width: 0;");
    expect(kpiCard).toContain("overflow: hidden;");

    const maintBlock = extractCssRule(appCss, ".maint-action-block");
    expect(maintBlock).toContain("background: transparent;");
    expect(maintBlock).toContain("border: none;");

    const sessionDetailList = extractCssRule(appCss, ".session-detail-pane .list");
    expect(sessionDetailList).toContain("background: var(--glass-recessed);");
    expect(sessionDetailList).toContain("backdrop-filter: none;");

    // No hard inline var(--bg) / var(--card) walls in SessionsView detail pane
    expect(sessionsTsx).not.toContain('background: "var(--bg)"');
    expect(sessionsTsx).not.toContain('background: "var(--card)"');

    // Hollow merge dots in History DAG match glass pane surface without line bleed
    expect(historyTsx).toContain("var(--dag-node-hollow)");

    // Prevent flex-shrink vertical collapse in scrollable detail panes & narrow-viewport wrapping
    expect(extractCssRule(appCss, ".session-detail-pane > *")).toContain("flex-shrink: 0;");
    expect(extractCssRule(appCss, ".commit-inspector > *")).toContain("flex-shrink: 0;");
    expect(extractCssRule(appCss, ".head-tree-panel")).toContain("flex-shrink: 0;");
    expect(extractCssRule(appCss, ".dlp-banner-card")).toContain("flex-shrink: 0;");
    expect(appCss).toContain("@media (max-width: 920px)");
    expect(extractCssRule(appCss, ".remote-entry-head > :first-child")).toContain("260px");
    expect(sessionsTsx).toContain('flex: "1 1 260px"');
  });

  test("keeps ZERO backdrop-filter on repeating virtualized/list rows and provides reduced-transparency fallbacks", () => {
    for (const rowSelector of [".session-row", ".commit-row", ".list-row", ".nav-item"]) {
      const rule = extractCssRule(appCss, rowSelector);
      expect(rule.length).toBeGreaterThan(0);
      expect(rule).not.toContain("backdrop-filter");
    }

    // Strict single overflow-x: auto invariant in app.css
    expect([...appCss.matchAll(/overflow-x\s*:\s*auto/g)].length).toBe(1);

    // Accessibility reduced-transparency fallbacks in both stylesheets
    expect(appCss).toContain("@media (prefers-reduced-transparency: reduce)");
    expect(appCss).toContain("@media (prefers-reduced-transparency: reduce) and (prefers-color-scheme: dark)");
    expect(popoverCss).toContain("@media (prefers-reduced-transparency: reduce)");
    expect(popoverCss).toContain("@media (prefers-reduced-transparency: reduce) and (prefers-color-scheme: dark)");
  });

  test("wires native macOS UnderWindowBackground vibrancy on main window and dual-window NSAppearance sync", () => {
    expect(libRs).toContain("fn apply_macos_main_vibrancy");
    expect(libRs).toContain("Effect::UnderWindowBackground");
    expect(libRs).toContain("EffectState::Active");
    expect(libRs).toContain("set_background_color(Some(Color(0, 0, 0, 0)))");

    expect(trayRs).toContain("pub fn set_macos_window_appearance");
    expect(trayRs).toContain("pub fn set_macos_popover_appearance");
    expect(trayRs).toContain('get_webview_window("main")');
  });
});
