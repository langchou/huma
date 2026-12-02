export interface DagCommitInput {
  sha: string;
  parents: string[];
}

export interface DagEdge {
  fromLane: number;
  toLane: number;
  colorIndex: number;
  kind: "straight" | "merge" | "branch";
}

export interface DagRowLayout {
  sha: string;
  lane: number;
  colorIndex: number;
  isMerge: boolean;
  /** Active lanes entering the top of this row (before node). */
  lanesIn: Array<{ lane: number; colorIndex: number }>;
  /** Active lanes leaving the bottom of this row (after node). */
  lanesOut: Array<{ lane: number; colorIndex: number }>;
  /** Edges connecting from this commit's node down toward parent lanes. */
  edgesDown: DagEdge[];
  /** Edges converging from other lanes into this commit's node (when multiple tips point here). */
  edgesIn: DagEdge[];
  maxLanes: number;
}

export const DAG_LANE_COLORS = [
  "var(--c1)",
  "var(--c2)",
  "var(--c3)",
  "var(--c4)",
  "var(--c5)",
  "var(--c6)",
  "var(--c7)",
] as const;

interface ActiveSlot {
  expectedSha: string;
  colorIndex: number;
}

/**
 * Pure multi-lane topological DAG layout builder for Git commit graphs.
 * Assigns stable colored lanes to branches, draws pass-through rails,
 * merge curves for multi-parent commits, and collapses converging lanes cleanly.
 */
export function buildDagLayout(commits: DagCommitInput[]): DagRowLayout[] {
  if (commits.length === 0) {
    return [];
  }

  const slots: Array<ActiveSlot | null> = [];
  let nextColor = 0;
  let globalMaxLanes = 1;

  const allocSlot = (expectedSha: string, preferredColor?: number): number => {
    const colorIndex = preferredColor ?? nextColor++ % DAG_LANE_COLORS.length;
    const emptyIdx = slots.findIndex((s) => s === null);
    if (emptyIdx !== -1) {
      slots[emptyIdx] = { expectedSha, colorIndex };
      return emptyIdx;
    }
    slots.push({ expectedSha, colorIndex });
    return slots.length - 1;
  };

  const trimTrailingNulls = () => {
    while (slots.length > 0 && slots[slots.length - 1] === null) {
      slots.pop();
    }
  };

  const snapshotLanes = (): Array<{ lane: number; colorIndex: number }> => {
    const active: Array<{ lane: number; colorIndex: number }> = [];
    for (let i = 0; i < slots.length; i += 1) {
      const s = slots[i];
      if (s !== null) {
        active.push({ lane: i, colorIndex: s.colorIndex });
      }
    }
    return active;
  };

  const rows: DagRowLayout[] = [];

  for (const commit of commits) {
    const lanesIn = snapshotLanes();

    // Find all lanes currently expecting this commit SHA (matching either full or short prefix)
    const matchingLanes: number[] = [];
    for (let i = 0; i < slots.length; i += 1) {
      const slot = slots[i];
      if (
        slot !== null &&
        (slot.expectedSha === commit.sha ||
          commit.sha.startsWith(slot.expectedSha) ||
          slot.expectedSha.startsWith(commit.sha))
      ) {
        matchingLanes.push(i);
      }
    }

    let lane: number;
    let colorIndex: number;
    const edgesIn: DagEdge[] = [];

    if (matchingLanes.length > 0) {
      lane = matchingLanes[0];
      colorIndex = slots[lane]!.colorIndex;
      // Collapse any duplicate lanes converging onto this same commit
      for (let k = 1; k < matchingLanes.length; k += 1) {
        const dupLane = matchingLanes[k];
        const dupSlot = slots[dupLane]!;
        edgesIn.push({
          fromLane: dupLane,
          toLane: lane,
          colorIndex: dupSlot.colorIndex,
          kind: "branch",
        });
        slots[dupLane] = null;
      }
    } else {
      lane = allocSlot(commit.sha);
      colorIndex = slots[lane]!.colorIndex;
    }

    const edgesDown: DagEdge[] = [];
    const parents = commit.parents;

    if (parents.length === 0) {
      // Root commit terminates its lane
      slots[lane] = null;
    } else {
      // First parent continues down the commit's own lane (unless already tracked elsewhere)
      const firstParent = parents[0];
      const existingFirstIdx = slots.findIndex(
        (s, idx) =>
          idx !== lane &&
          s !== null &&
          (s.expectedSha === firstParent ||
            firstParent.startsWith(s.expectedSha) ||
            s.expectedSha.startsWith(firstParent)),
      );

      if (existingFirstIdx !== -1) {
        slots[lane] = null;
        edgesDown.push({
          fromLane: lane,
          toLane: existingFirstIdx,
          colorIndex,
          kind: "branch",
        });
      } else {
        slots[lane] = { expectedSha: firstParent, colorIndex };
        edgesDown.push({
          fromLane: lane,
          toLane: lane,
          colorIndex,
          kind: "straight",
        });
      }

      // Secondary parents (merge commits) branch out to existing or newly allocated lanes
      for (let p = 1; p < parents.length; p += 1) {
        const parentSha = parents[p];
        const existingParentIdx = slots.findIndex(
          (s) =>
            s !== null &&
            (s.expectedSha === parentSha ||
              parentSha.startsWith(s.expectedSha) ||
              s.expectedSha.startsWith(parentSha)),
        );

        if (existingParentIdx !== -1) {
          edgesDown.push({
            fromLane: lane,
            toLane: existingParentIdx,
            colorIndex: slots[existingParentIdx]!.colorIndex,
            kind: "merge",
          });
        } else {
          const newLane = allocSlot(parentSha);
          edgesDown.push({
            fromLane: lane,
            toLane: newLane,
            colorIndex: slots[newLane]!.colorIndex,
            kind: "merge",
          });
        }
      }
    }

    trimTrailingNulls();
    const lanesOut = snapshotLanes();
    const rowWidthLanes = Math.max(
      lane + 1,
      ...lanesIn.map((l) => l.lane + 1),
      ...lanesOut.map((l) => l.lane + 1),
      ...edgesDown.map((e) => Math.max(e.fromLane, e.toLane) + 1),
      ...edgesIn.map((e) => Math.max(e.fromLane, e.toLane) + 1),
    );
    if (rowWidthLanes > globalMaxLanes) {
      globalMaxLanes = rowWidthLanes;
    }

    rows.push({
      sha: commit.sha,
      lane,
      colorIndex,
      isMerge: parents.length > 1,
      lanesIn,
      lanesOut,
      edgesDown,
      edgesIn,
      maxLanes: rowWidthLanes,
    });
  }

  for (const row of rows) {
    row.maxLanes = globalMaxLanes;
  }

  return rows;
}
