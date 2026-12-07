import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  type AgentSelectOption,
  filterAgentSelectOptions,
} from "../../components/AgentSelect.tsx";
import { ALL_HARNESS_TYPES } from "../agent-icons-data.ts";
import { getHarnessMeta, getTranslations } from "../i18n.ts";

describe("filterAgentSelectOptions — searchable dropdown scaling across 35+ agents", () => {
  const allOptions: AgentSelectOption[] = [
    {
      value: "all",
      label: "全部 Agent",
      count: 120,
      searchText: "全部 agent all overview 总览 全部",
    },
    ...ALL_HARNESS_TYPES.map((harness, i) => {
      const meta = getHarnessMeta(harness);
      return {
        value: harness,
        label: meta.displayName,
        count: i,
        searchText: `${meta.displayName} ${harness}`.toLowerCase(),
      };
    }),
  ];

  test("returns all 36 options (All + 35 harnesses) when query is empty or whitespace", () => {
    expect(filterAgentSelectOptions(allOptions, "").length).toBe(36);
    expect(filterAgentSelectOptions(allOptions, "   ").length).toBe(36);
  });

  test("matches by display name and canonical harness slug case-insensitively", () => {
    const claudeMatches = filterAgentSelectOptions(allOptions, "CLAUDE");
    expect(claudeMatches.map((o) => o.value)).toEqual(["claude-code", "claude-desktop"]);

    const slugMatch = filterAgentSelectOptions(allOptions, "agy-cli");
    expect(slugMatch.map((o) => o.value)).toEqual(["agy-cli"]);

    const multiWord = filterAgentSelectOptions(allOptions, "kimi code");
    expect(multiWord.map((o) => o.value)).toEqual(["kimi"]);

    const t3NameMatch = filterAgentSelectOptions(allOptions, "T3 Code");
    expect(t3NameMatch.map((o) => o.value)).toEqual(["t3code"]);

    const t3SlugMatch = filterAgentSelectOptions(allOptions, "t3code");
    expect(t3SlugMatch.map((o) => o.value)).toEqual(["t3code"]);

    const allScopeMatch = filterAgentSelectOptions(allOptions, "总览");
    expect(allScopeMatch.map((o) => o.value)).toEqual(["all"]);
  });

  test("returns empty array cleanly when no agent matches query", () => {
    expect(filterAgentSelectOptions(allOptions, "nonexistent-agent-xyz")).toEqual([]);
  });
});

describe("Unified zero-scroll searchable AgentSelect contracts (Popover, Overview & Sessions)", () => {
  const agentSelectTsx = readFileSync(
    resolve(import.meta.dir, "../../components/AgentSelect.tsx"),
    "utf-8",
  );
  const popoverTsx = readFileSync(
    resolve(import.meta.dir, "../../popover/TrayPopoverApp.tsx"),
    "utf-8",
  );
  const overviewTsx = readFileSync(
    resolve(import.meta.dir, "../../views/OverviewView.tsx"),
    "utf-8",
  );
  const popoverCss = readFileSync(
    resolve(import.meta.dir, "../../styles/popover.css"),
    "utf-8",
  );
  const appCss = readFileSync(
    resolve(import.meta.dir, "../../styles/app.css"),
    "utf-8",
  );

  test("AgentSelect supports searchable mode, popover variant, keyboard navigation, and empty-match feedback", () => {
    expect(agentSelectTsx).toContain("searchable?: boolean;");
    expect(agentSelectTsx).toContain('variant?: "default" | "popover";');
    expect(agentSelectTsx).toContain("allIcon?: ReactNode;");
    expect(agentSelectTsx).toContain("triggerMeta?: string;");
    expect(agentSelectTsx).toContain("maxHeight?: number;");
    expect(agentSelectTsx).toContain("filterAgentSelectOptions");
    expect(agentSelectTsx).toContain("agent-select-search-input");
    expect(agentSelectTsx).toContain("agent-select-empty");
    // Space key must not hijack typing inside the search input
    expect(agentSelectTsx).toContain("if (isSearchInput) return;");
    // Escape stops propagation so closing dropdown inside Popover does not hide the popover window
    expect(agentSelectTsx).toContain("ev.stopPropagation();");
  });

  test("TrayPopoverApp replaces horizontal-scrolling pill strip with searchable AgentSelect + one-click reset", () => {
    expect(popoverTsx).toContain('import { AgentSelect } from "../components/AgentSelect.tsx"');
    expect(popoverTsx).toContain('variant="popover"');
    expect(popoverTsx).toContain("searchable");
    expect(popoverTsx).toContain("pop-agent-reset-btn");
    expect(popoverTsx).toContain("!ev.defaultPrevented");
    expect(popoverTsx).not.toContain("pop-agent-strip");
    expect(popoverTsx).not.toContain("handlePillStripWheel");
    expect(popoverCss).not.toContain("overflow-x: auto");
    expect(popoverCss).not.toContain(".pop-agent-strip");
  });

  test("OverviewView replaces wrapping pill row with unified searchable AgentSelect + reset + view sessions link", () => {
    expect(overviewTsx).toContain('import { AgentSelect } from "../components/AgentSelect.tsx"');
    expect(overviewTsx).toContain('className="ov-agent-select"');
    expect(overviewTsx).toContain("ov-agent-reset-btn");
    expect(overviewTsx).toContain("ov-scope-sessions-link");
    expect(overviewTsx).not.toContain("ov-agent-strip");
    expect(overviewTsx).not.toContain("ov-agent-more-pill");
    expect(appCss).not.toContain(".ov-agent-strip");
    expect(appCss).toContain(".agent-select-search-input:focus-visible");
  });

  test("i18n bundles define bilingual search placeholder, empty state, and agent count badge", () => {
    const zh = getTranslations("zh-CN");
    const en = getTranslations("en");

    expect(zh.sessions.agentSearchPlaceholder).toBe("搜索 Agent…");
    expect(en.sessions.agentSearchPlaceholder).toBe("Search agents…");
    expect(zh.sessions.agentSearchEmpty).toBe("未找到匹配的 Agent");
    expect(en.sessions.agentSearchEmpty).toBe("No matching agents");
    expect(zh.sessions.agentCountBadge(10)).toBe("10 个 Agent");
    expect(en.sessions.agentCountBadge(1)).toBe("1 agent");
    expect(en.sessions.agentCountBadge(10)).toBe("10 agents");
  });
});
