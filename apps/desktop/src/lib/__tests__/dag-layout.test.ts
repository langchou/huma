import { describe, expect, test } from "bun:test";
import { buildDagLayout } from "../dag-layout.ts";

describe("buildDagLayout", () => {
  test("lays out a linear chain in a single lane", () => {
    const layout = buildDagLayout([
      { sha: "aaa1111", parents: ["bbb2222"] },
      { sha: "bbb2222", parents: ["ccc3333"] },
      { sha: "ccc3333", parents: [] },
    ]);

    expect(layout).toHaveLength(3);
    expect(layout.map((r) => r.lane)).toEqual([0, 0, 0]);
    expect(layout[0].maxLanes).toBe(1);
    expect(layout[0].isMerge).toBe(false);
    expect(layout[0].edgesDown).toEqual([
      { fromLane: 0, toLane: 0, colorIndex: 0, kind: "straight" },
    ]);
    expect(layout[2].edgesDown).toEqual([]);
    expect(layout[2].lanesOut).toEqual([]);
  });

  test("assigns a second lane for a merge commit and merges back to common base", () => {
    const layout = buildDagLayout([
      { sha: "merge01", parents: ["main002", "dev0001"] },
      { sha: "dev0001", parents: ["base000"] },
      { sha: "main002", parents: ["base000"] },
      { sha: "base000", parents: [] },
    ]);

    expect(layout[0].isMerge).toBe(true);
    expect(layout[0].lane).toBe(0);
    expect(layout[0].edgesDown).toHaveLength(2);
    expect(layout[0].edgesDown[1].kind).toBe("merge");
    expect(layout[0].edgesDown[1].toLane).toBe(1);

    // Side device branch commit sits on lane 1 while lane 0 passes through
    expect(layout[1].sha).toBe("dev0001");
    expect(layout[1].lane).toBe(1);
    expect(layout[1].lanesIn.map((l) => l.lane)).toEqual([0, 1]);

    // main002 sits on lane 0 and converges onto base000's existing slot
    expect(layout[2].sha).toBe("main002");
    expect(layout[2].lane).toBe(0);
    expect(layout[2].edgesDown[0].kind).toBe("branch");

    // base000 terminates cleanly
    expect(layout[3].sha).toBe("base000");
    expect(layout[3].edgesDown).toEqual([]);
    expect(layout[3].lanesOut).toEqual([]);
    expect(layout[0].maxLanes).toBe(2);
  });

  test("handles empty input and multi-parent octopus merges gracefully", () => {
    expect(buildDagLayout([])).toEqual([]);

    const layout = buildDagLayout([
      { sha: "octo", parents: ["p1", "p2", "p3"] },
      { sha: "p3", parents: ["root"] },
      { sha: "p2", parents: ["root"] },
      { sha: "p1", parents: ["root"] },
      { sha: "root", parents: [] },
    ]);

    expect(layout[0].isMerge).toBe(true);
    expect(layout[0].edgesDown).toHaveLength(3);
    expect(layout[0].maxLanes).toBe(3);
    expect(layout[4].lanesOut).toEqual([]);
  });
});
