import { describe, expect, test } from "bun:test";
import {
  aggregateChangelog,
  compareSemver,
  parseChangelogMarkdown,
  resolveUpdateChangelog,
} from "../changelog-merge.ts";
import type { DesktopUpdateState, RecentReleaseEntry } from "../types.ts";

const SAMPLE_RELEASES: RecentReleaseEntry[] = [
  {
    version: "0.3.3",
    tag: "v0.3.3",
    notesByLocale: {
      "zh-CN": `### 新功能
- 新增按 Agent 分组的会话浏览器，支持 \`merges.json\` 轨迹查看。
### 改进与优化
- 静态 \`latest.json\` 内嵌近 25 个版本双语变更记录。`,
      en: `### Features
- Added agent-grouped Sessions browser with \`merges.json\` timeline inspection.
### Improvements
- Embedded recent bilingual release notes inside static \`latest.json\`.`,
    },
  },
  {
    version: "0.3.2",
    tag: "v0.3.2",
    notesByLocale: {
      "zh-CN": `### 新功能
- 支持语义 Diff 与原始 Git Diff 双视图切换。
### 问题修复
- 修复 \`HumaConfigSchema\` 写配置时误清除 \`config.update\` 的问题。`,
      en: `### Features
- Added dual Semantic IR / Raw Git diff switcher.
### Bug Fixes
- Preserved shared \`config.update\` inside \`HumaConfigSchema\`.`,
    },
  },
  {
    version: "0.3.1",
    tag: "v0.3.1",
    notesByLocale: {
      "zh-CN": `### 安全增强
- 强制 fail-closed SHA256SUMS 校验并在镜像异常时自动回退官方 GitHub。`,
      en: `### Security
- Enforced fail-closed SHA256SUMS verification with automatic GitHub failover.`,
    },
  },
  {
    version: "0.2.7",
    tag: "v0.2.7",
    notesByLocale: {
      "zh-CN": `### 新功能
- 旧版本内容不应出现在自 0.2.7 以来的聚合结果中。`,
      en: `### Features
- Older release should be excluded when updating from 0.2.7.`,
    },
  },
  {
    version: "0.3.4",
    tag: "v0.3.4",
    notesByLocale: {
      "zh-CN": `### 新功能
- 高于 targetVersion 的未来版本不应被纳入。`,
      en: `### Features
- Version above targetVersion must be excluded.`,
    },
  },
];

describe("compareSemver", () => {
  test("compares standard semver strings with or without v prefix", () => {
    expect(compareSemver("0.3.0", "0.2.7")).toBeGreaterThan(0);
    expect(compareSemver("v0.3.10", "v0.3.2")).toBeGreaterThan(0);
    expect(compareSemver("v0.3.0", "0.3.0")).toBe(0);
    expect(compareSemver("0.3.0-rc.1", "0.3.0")).toBeLessThan(0);
    expect(compareSemver("0.3.0-rc.2", "0.3.0-rc.1")).toBeGreaterThan(0);
  });
});

describe("parseChangelogMarkdown", () => {
  test("classifies bilingual headings into canonical buckets", () => {
    const bullets = parseChangelogMarkdown(`
### Added
- Feature one
### Performance
- Faster upload
### Bug Fixes
- Fixed race
### Security
- Verified SHA-256
`);
    expect(bullets).toEqual([
      { category: "features", text: "Feature one" },
      { category: "improvements", text: "Faster upload" },
      { category: "fixes", text: "Fixed race" },
      { category: "security", text: "Verified SHA-256" },
    ]);
  });
});

describe("aggregateChangelog", () => {
  test("aggregates releases strictly between currentVersion and targetVersion in zh-CN", () => {
    const result = aggregateChangelog(SAMPLE_RELEASES, "0.2.7", "0.3.3", "zh-CN");
    expect(result.stackedCount).toBe(3);
    expect(result.firstNewVersion).toBe("0.3.1");
    expect(result.latestVersion).toBe("0.3.3");

    const titles = result.sections.map((s) => s.title);
    expect(titles).toEqual(["新功能", "改进与优化", "问题修复", "安全增强"]);

    const featItems = result.sections[0].items;
    expect(featItems).toHaveLength(2);
    expect(featItems[0].version).toBe("v0.3.3");
    expect(featItems[1].version).toBe("v0.3.2");

    // Ensures excluded versions do not leak in
    const allTexts = result.sections.flatMap((s) => s.items.map((i) => i.text)).join("\n");
    expect(allTexts).not.toContain("旧版本内容");
    expect(allTexts).not.toContain("未来版本");
  });

  test("aggregates releases in English with originating version tags", () => {
    const result = aggregateChangelog(SAMPLE_RELEASES, "0.2.7", "0.3.3", "en");
    expect(result.stackedCount).toBe(3);
    expect(result.sections.map((s) => s.title)).toEqual([
      "Features",
      "Improvements",
      "Bug Fixes",
      "Security",
    ]);
    expect(result.sections[3].items).toEqual([
      {
        text: "Enforced fail-closed SHA256SUMS verification with automatic GitHub failover.",
        version: "v0.3.1",
      },
    ]);
  });

  test("falls back cleanly to single-release notes when recentReleases is empty", () => {
    const result = aggregateChangelog(
      [],
      "0.2.7",
      "0.3.0",
      "en",
      "### Features\n- Initial Tauri v2 desktop release.",
    );
    expect(result.stackedCount).toBe(1);
    expect(result.firstNewVersion).toBe("0.3.0");
    expect(result.sections).toEqual([
      {
        title: "Features",
        items: [{ text: "Initial Tauri v2 desktop release.", version: "v0.3.0" }],
      },
    ]);
  });
});

describe("resolveUpdateChangelog", () => {
  test("uses backend pre-aggregated sections and localizes section headings", () => {
    const state: DesktopUpdateState = {
      phase: "available",
      currentVersion: "0.2.7",
      latestVersion: "0.3.2",
      canSelfUpdate: true,
      stackedCount: 2,
      firstNewVersion: "0.3.1",
      aggregatedSections: [
        {
          title: "Features",
          items: [{ text: "Added History DAG", version: "0.3.2" }],
        },
        {
          title: "Bug Fixes",
          items: [{ text: "Fixed proxy retry", version: "v0.3.1" }],
        },
      ],
    };

    const zh = resolveUpdateChangelog(state, "zh-CN");
    expect(zh.stackedCount).toBe(2);
    expect(zh.firstNewVersion).toBe("0.3.1");
    expect(zh.sections[0].title).toBe("新功能");
    expect(zh.sections[0].items[0].version).toBe("v0.3.2");
    expect(zh.sections[1].title).toBe("问题修复");
    expect(zh.sections[1].items[0].version).toBe("v0.3.1");
  });
});
