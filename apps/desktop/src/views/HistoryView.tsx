import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import "../styles/sessions-history-spotify.css";
import { AgentIcon } from "../components/AgentIcon.tsx";
import {
  IconArrowDown,
  IconArrowUp,
  IconArrowUpRight,
  IconBranch,
  IconCamera,
  IconCopy,
  IconRemotes,
  IconSearch,
  IconSync,
  IconTag,
  IconX,
} from "../components/Icons.tsx";
import { buildDagLayout, DAG_LANE_COLORS, type DagRowLayout } from "../lib/dag-layout.ts";
import {
  formatRelativeTime,
  getHarnessMeta,
  type TranslationBundle,
} from "../lib/i18n.ts";
import { formatIpcError, humaApi } from "../lib/ipc.ts";
import { parseSessionTouchedEntry } from "../lib/session-helpers.ts";
import type {
  GitCommitDetail,
  GitLogEntry,
  GitRefsResult,
  Locale,
} from "../lib/types.ts";

interface HistoryViewProps {
  embedded?: boolean;
  refs: GitRefsResult | null;
  commits: GitLogEntry[];
  hasMore: boolean;
  selectedCommitSha: string | null;
  locale: Locale;
  tr: TranslationBundle;
  busyOp: string | null;
  onSelectCommitSha: (sha: string) => void;
  onSnapshot: () => Promise<void>;
  onPull: () => Promise<void>;
  onPush: () => Promise<void>;
  onSync: () => Promise<void>;
  onCreateCheckpoint: (name?: string, message?: string) => Promise<void>;
  onSwitchBranch: (name: string) => Promise<void>;
  onMergeRef: (refName: string) => Promise<void>;
  onLoadMore: () => Promise<void>;
  onOpenSession: (projectFingerprint: string, sessionSlug: string) => void;
  onCopyText: (text: string) => void;
  onNotify: (msg: string, tone?: "info" | "success" | "error") => void;
  refreshToken: number;
}

const ROW_HEIGHT = 40;
const LANE_SPACING = 15;
const LANE_PAD_X = 12;

function laneX(lane: number): number {
  return LANE_PAD_X + lane * LANE_SPACING;
}

function DagCellSvg({ row }: { row: DagRowLayout }) {
  const width = Math.max(44, LANE_PAD_X * 2 + (row.maxLanes - 1) * LANE_SPACING + 4);
  const cy = ROW_HEIGHT / 2;
  const cx = laneX(row.lane);
  const nodeColor = DAG_LANE_COLORS[row.colorIndex % DAG_LANE_COLORS.length];

  const inByLane = new Map(row.lanesIn.map((l) => [l.lane, l.colorIndex]));
  const outByLane = new Map(row.lanesOut.map((l) => [l.lane, l.colorIndex]));

  const passThroughLanes = new Set<number>();
  for (const l of row.lanesIn) {
    if (l.lane !== row.lane && outByLane.has(l.lane)) {
      passThroughLanes.add(l.lane);
    }
  }

  return (
    <svg
      width={width}
      height={ROW_HEIGHT}
      viewBox={`0 0 ${width} ${ROW_HEIGHT}`}
      style={{ flexShrink: 0 }}
      aria-hidden="true"
    >
      {/* Continuous pass-through rails */}
      {Array.from(passThroughLanes).map((l) => {
        const x = laneX(l);
        const col = DAG_LANE_COLORS[(inByLane.get(l) ?? 0) % DAG_LANE_COLORS.length];
        return (
          <line
            key={`pass-${l}`}
            x1={x}
            y1={0}
            x2={x}
            y2={ROW_HEIGHT}
            stroke={col}
            strokeWidth={1.9}
            opacity={0.78}
          />
        );
      })}

      {/* Incoming line on this commit's own lane */}
      {inByLane.has(row.lane) && (
        <line
          x1={cx}
          y1={0}
          x2={cx}
          y2={cy}
          stroke={nodeColor}
          strokeWidth={2}
        />
      )}

      {/* Converging curves from duplicate lanes into this node */}
      {row.edgesIn.map((edge, idx) => {
        const fx = laneX(edge.fromLane);
        const col = DAG_LANE_COLORS[edge.colorIndex % DAG_LANE_COLORS.length];
        return (
          <path
            key={`in-${idx}`}
            d={`M ${fx} 0 C ${fx} ${cy * 0.65}, ${cx} ${cy * 0.35}, ${cx} ${cy}`}
            fill="none"
            stroke={col}
            strokeWidth={1.9}
          />
        );
      })}

      {/* Outgoing edges from this node down toward parents */}
      {row.edgesDown.map((edge, idx) => {
        const tx = laneX(edge.toLane);
        const col = DAG_LANE_COLORS[edge.colorIndex % DAG_LANE_COLORS.length];
        if (edge.fromLane === edge.toLane) {
          return (
            <line
              key={`down-${idx}`}
              x1={cx}
              y1={cy}
              x2={tx}
              y2={ROW_HEIGHT}
              stroke={col}
              strokeWidth={2}
            />
          );
        }
        return (
          <path
            key={`down-${idx}`}
            d={`M ${cx} ${cy} C ${cx} ${cy + 10}, ${tx} ${cy + 4}, ${tx} ${ROW_HEIGHT}`}
            fill="none"
            stroke={col}
            strokeWidth={1.9}
          />
        );
      })}

      {/* Commit node dot */}
      <circle
        cx={cx}
        cy={cy}
        r={row.isMerge ? 4.6 : 3.6}
        fill={row.isMerge ? "var(--dag-node-hollow)" : nodeColor}
        stroke={nodeColor}
        strokeWidth={row.isMerge ? 2.2 : 1.6}
      />
    </svg>
  );
}

function classifyRefPill(refLabel: string): { kind: "head" | "device" | "tag" | "remote"; label: string } {
  const clean = refLabel.trim();
  if (clean.startsWith("HEAD ->") || clean === "HEAD") {
    return { kind: "head", label: clean };
  }
  if (clean.startsWith("tag:") || clean.startsWith("checkpoint/")) {
    return { kind: "tag", label: clean.replace(/^tag:\s*/, "") };
  }
  if (clean.includes("device/")) {
    return { kind: clean.startsWith("origin/") ? "remote" : "device", label: clean };
  }
  if (clean.includes("/")) {
    return { kind: "remote", label: clean };
  }
  return { kind: "device", label: clean };
}

export function HistoryView({
  embedded = false,
  refs,
  commits,
  hasMore,
  selectedCommitSha,
  locale,
  tr,
  busyOp,
  onSelectCommitSha,
  onSnapshot,
  onPull,
  onPush,
  onSync,
  onCreateCheckpoint,
  onSwitchBranch,
  onMergeRef,
  onLoadMore,
  onOpenSession,
  onCopyText,
  onNotify,
  refreshToken,
}: HistoryViewProps) {
  const isZh = locale === "zh-CN";
  const [branchFilter, setBranchFilter] = useState<string>("all");
  const [search, setSearch] = useState("");
  const [diffTab, setDiffTab] = useState<"semantic" | "raw">("semantic");
  const [selectedFilePath, setSelectedFilePath] = useState<string | null>(null);
  const [detail, setDetail] = useState<GitCommitDetail | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(false);

  const [showCheckpointBar, setShowCheckpointBar] = useState(false);
  const [cpName, setCpName] = useState("");
  const [cpMsg, setCpMsg] = useState("");

  // Safe two-step confirmation for branch switch / merge actions from the narrow refs rail
  const [pendingRefAction, setPendingRefAction] = useState<{
    kind: "merge" | "switch";
    refName: string;
  } | null>(null);
  const [confirmingRefOp, setConfirmingRefOp] = useState(false);

  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const commitGraphRef = useRef<HTMLDivElement | null>(null);

  const filteredCommits = useMemo(() => {
    const q = search.trim().toLowerCase();
    return commits.filter((c) => {
      if (branchFilter !== "all") {
        const refMatch =
          c.refs.some((r) => r.includes(branchFilter)) ||
          c.branches.includes(branchFilter) ||
          c.checkpoints.includes(branchFilter) ||
          c.subject.includes(branchFilter);
        // Also keep ancestors visible if filtering by current head branch
        const isHeadBranch = branchFilter === refs?.headBranch;
        if (!refMatch && !(isHeadBranch && c.parents.length <= 2)) {
          return false;
        }
      }
      if (q) {
        const hay = `${c.subject} ${c.shortSha} ${c.sha} ${c.authorName} ${Object.values(c.trailers).join(" ")}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [commits, branchFilter, search, refs?.headBranch]);

  const dagRows = useMemo(
    () => buildDagLayout(filteredCommits.map((c) => ({ sha: c.sha, parents: c.parents }))),
    [filteredCommits],
  );

  const activeCommit = useMemo(() => {
    if (filteredCommits.length === 0) return null;
    if (selectedCommitSha) {
      const found = filteredCommits.find(
        (c) => c.sha === selectedCommitSha || c.shortSha === selectedCommitSha,
      );
      if (found) return found;
    }
    return filteredCommits[0];
  }, [filteredCommits, selectedCommitSha]);

  useEffect(() => {
    if (activeCommit && activeCommit.sha !== selectedCommitSha) {
      onSelectCommitSha(activeCommit.sha);
    }
  }, [activeCommit, selectedCommitSha, onSelectCommitSha]);

  useEffect(() => {
    setSelectedFilePath(null);
    if (!activeCommit) {
      setDetail(null);
      return;
    }
    let cancelled = false;
    setLoadingDetail(true);
    humaApi
      .gitCommitDetail({ sha: activeCommit.sha, includeSemanticDiff: true })
      .then((res) => {
        if (!cancelled) setDetail(res);
      })
      .catch((err) => {
        if (!cancelled) {
          setDetail(null);
          onNotify(formatIpcError(err), "error");
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingDetail(false);
      });
    return () => {
      cancelled = true;
    };
  }, [activeCommit?.sha, refreshToken]);

  const rawDiffLines = useMemo(() => {
    const raw = detail?.rawDiff || detail?.semanticDiff?.rawDiff || "";
    if (!raw) return [];
    const lines = raw.split(/\r?\n/);
    if (!selectedFilePath) return lines;

    // Filter unified diff to the selected file section when multiple diff --git blocks exist
    const hasGitHeaders = lines.some((l) => l.startsWith("diff --git "));
    if (!hasGitHeaders) return lines;
    const out: string[] = [];
    let include = false;
    for (const line of lines) {
      if (line.startsWith("diff --git ")) {
        include = line.includes(selectedFilePath);
      }
      if (include) out.push(line);
    }
    return out.length > 0 ? out : lines;
  }, [detail, selectedFilePath]);

  const handleSubmitCheckpoint = async (e: React.FormEvent) => {
    e.preventDefault();
    await onCreateCheckpoint(cpName.trim() || undefined, cpMsg.trim() || undefined);
    setCpName("");
    setCpMsg("");
    setShowCheckpointBar(false);
  };

  const semanticSessions = useMemo(() => {
    if (!detail?.semanticDiff) return [];
    return detail.semanticDiff.projects.flatMap((p) =>
      p.sessions.map((s) => ({ projectName: p.metaAfter?.name ?? p.fingerprint, session: s })),
    );
  }, [detail]);

  // Escape closes pending branch switch / merge confirmation dialog
  useEffect(() => {
    if (!pendingRefAction) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !confirmingRefOp) {
        e.preventDefault();
        setPendingRefAction(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [pendingRefAction, confirmingRefOp]);

  const navigateCommitByKey = useCallback(
    (key: string): boolean => {
      if (filteredCommits.length === 0) return false;
      if (key !== "ArrowDown" && key !== "ArrowUp" && key !== "Home" && key !== "End") {
        return false;
      }
      const curIdx = activeCommit
        ? filteredCommits.findIndex((c) => c.sha === activeCommit.sha)
        : -1;
      let nextIdx = 0;
      if (key === "ArrowDown") {
        nextIdx = curIdx < 0 ? 0 : Math.min(filteredCommits.length - 1, curIdx + 1);
      } else if (key === "ArrowUp") {
        nextIdx = curIdx < 0 ? 0 : Math.max(0, curIdx - 1);
      } else if (key === "End") {
        nextIdx = filteredCommits.length - 1;
      }
      const nextCommit = filteredCommits[nextIdx];
      if (!nextCommit) return false;
      onSelectCommitSha(nextCommit.sha);
      const container = commitGraphRef.current;
      if (container) {
        const rowEl = container.querySelector<HTMLElement>(
          `button.commit-row[data-commit-sha="${nextCommit.sha}"]`,
        );
        rowEl?.scrollIntoView({ block: "nearest" });
      }
      return true;
    },
    [filteredCommits, activeCommit, onSelectCommitSha],
  );

  const handleConfirmRefAction = async () => {
    if (!pendingRefAction || confirmingRefOp) return;
    setConfirmingRefOp(true);
    try {
      if (pendingRefAction.kind === "merge") {
        await onMergeRef(pendingRefAction.refName);
      } else {
        await onSwitchBranch(pendingRefAction.refName);
      }
      setPendingRefAction(null);
    } finally {
      setConfirmingRefOp(false);
    }
  };

  const currentBranchName = refs?.headBranch || "main";

  const searchControl = (
    <div className="search-wrap" style={{ width: embedded ? 240 : 264, maxWidth: "100%" }}>
      <IconSearch size={13} />
      <input
        ref={searchInputRef}
        type="text"
        className={`input input-sm ${search ? "has-clear" : ""}`}
        aria-label={tr.history.searchPlaceholder}
        value={search}
        onChange={(e) => setSearch(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape" && search.length > 0) {
            e.preventDefault();
            setSearch("");
            return;
          }
          if ((e.key === "ArrowDown" || e.key === "ArrowUp") && navigateCommitByKey(e.key)) {
            e.preventDefault();
          }
        }}
        placeholder={tr.history.searchPlaceholder}
      />
      {search.length > 0 && (
        <button
          type="button"
          className="sp-search-clear"
          aria-label={isZh ? "清空过滤" : "Clear filter"}
          onClick={() => {
            setSearch("");
            searchInputRef.current?.focus();
          }}
        >
          <IconX size={10} />
        </button>
      )}
    </div>
  );

  const toolbarActions = (
    <div className="sp-history-actions-group">
      <button
        type="button"
        className="btn btn-sm chrome"
        data-kubai-trigger=""
        onClick={onSnapshot}
        disabled={busyOp !== null}
      >
        <IconCamera size={13} />
        <span>{tr.history.snapshot}</span>
      </button>
      <button
        type="button"
        className="btn btn-sm chrome"
        data-kubai-trigger=""
        onClick={onPull}
        disabled={busyOp !== null}
      >
        <IconArrowDown size={13} />
        <span>{tr.history.pull}</span>
      </button>
      <button
        type="button"
        className="btn btn-sm chrome"
        data-kubai-trigger=""
        onClick={onPush}
        disabled={busyOp !== null}
      >
        <IconArrowUp size={13} />
        <span>{tr.history.push}</span>
      </button>
      <button
        type="button"
        className="btn btn-sm btn-primary chrome"
        data-kubai-trigger=""
        onClick={onSync}
        disabled={busyOp !== null}
      >
        <IconSync size={13} className={busyOp === "sync" ? "spin" : undefined} />
        <span>{tr.history.sync}</span>
      </button>
      <button
        type="button"
        className="btn btn-sm chrome"
        data-kubai-trigger=""
        onClick={() => setShowCheckpointBar((v) => !v)}
        disabled={busyOp !== null}
      >
        <IconTag size={13} />
        <span>{tr.history.checkpoint}</span>
      </button>
    </div>
  );

  return (
    <div className={`history-layout${embedded ? " is-embedded" : ""}`}>
      {embedded ? (
        <div className="sp-history-embedded-bar">
          {toolbarActions}
          {searchControl}
        </div>
      ) : (
        <header className="sp-history-header">
          <div className="sp-history-title-row">
            <div className="sp-history-heading-group">
              <h1 className="sp-history-title">{tr.history.title}</h1>
              <span className="sp-history-head-meta tabular">
                {currentBranchName} · {commits.length} {isZh ? "笔提交" : "commits"}
              </span>
            </div>

            {searchControl}
          </div>

          <div className="git-toolbar">{toolbarActions}</div>
        </header>
      )}

      {showCheckpointBar && (
        <form className="checkpoint-bar" onSubmit={handleSubmitCheckpoint}>
          <span style={{ fontSize: 12.5, fontWeight: 600 }}>{tr.history.checkpointPromptTitle}</span>
          <input
            type="text"
            className="input input-sm mono"
            style={{ width: 190 }}
            aria-label={tr.history.checkpointNamePlaceholder}
            value={cpName}
            onChange={(e) => setCpName(e.target.value)}
            placeholder={tr.history.checkpointNamePlaceholder}
          />
          <input
            type="text"
            className="input input-sm"
            style={{ flex: 1, minWidth: 160 }}
            aria-label={tr.history.checkpointMsgPlaceholder}
            value={cpMsg}
            onChange={(e) => setCpMsg(e.target.value)}
            placeholder={tr.history.checkpointMsgPlaceholder}
          />
          <button type="submit" className="btn btn-sm btn-primary chrome">
            {tr.history.create}
          </button>
          <button
            type="button"
            className="btn btn-sm chrome"
            onClick={() => setShowCheckpointBar(false)}
          >
            {tr.history.cancel}
          </button>
        </form>
      )}

      {/* 3-Pane Workspace */}
      <div className="history-body">
        {/* Left Refs Rail */}
        <aside className="refs-rail chrome" aria-label={tr.history.localBranches}>
          <div className="ref-group">
            <div className="ref-group-title">{tr.history.localBranches}</div>
            <div className={`ref-row ${branchFilter === "all" ? "active" : ""}`}>
              <button
                type="button"
                className="ref-row-btn"
                onClick={() => setBranchFilter("all")}
              >
                <span className="truncate">{tr.history.allBranches}</span>
              </button>
              <span className="nav-badge tabular">{commits.length}</span>
            </div>

            {(refs?.localBranches ?? []).map((b) => (
              <div
                key={b.name}
                className={`ref-row ${branchFilter === b.name ? "active" : ""}`}
              >
                <button
                  type="button"
                  className="ref-row-btn mono"
                  onClick={() => setBranchFilter(b.name)}
                  title={`${b.name} (${b.shortSha})`}
                >
                  <IconBranch size={12} style={{ flexShrink: 0, color: "var(--sp-muted)" }} />
                  <span className="truncate">{b.name}</span>
                  {b.isCurrent && <span className="sp-ref-head-badge">HEAD</span>}
                </button>
                {!b.isCurrent && (b.isDeviceBranch || (b.ahead ?? 0) > 0) ? (
                  <button
                    type="button"
                    className="sp-ref-action-btn"
                    title={tr.history.mergeIntoCurrent}
                    aria-label={`${tr.history.mergeBtn} ${b.name}`}
                    onClick={() => setPendingRefAction({ kind: "merge", refName: b.name })}
                    disabled={busyOp !== null}
                  >
                    {tr.history.mergeBtn}
                  </button>
                ) : !b.isCurrent ? (
                  <button
                    type="button"
                    className="sp-ref-action-btn"
                    aria-label={`${tr.history.switchBranch} ${b.name}`}
                    onClick={() => setPendingRefAction({ kind: "switch", refName: b.name })}
                    disabled={busyOp !== null}
                  >
                    {tr.history.switchBranch}
                  </button>
                ) : null}
              </div>
            ))}
          </div>

          {(refs?.remoteBranches ?? []).length > 0 && (
            <div className="ref-group">
              <div className="ref-group-title">{tr.history.remoteBranches}</div>
              {refs!.remoteBranches.map((rb) => (
                <div
                  key={rb.fullName}
                  className={`ref-row ${branchFilter === rb.fullName ? "active" : ""}`}
                >
                  <button
                    type="button"
                    className="ref-row-btn mono"
                    onClick={() => setBranchFilter(rb.fullName)}
                    title={rb.fullName}
                  >
                    <IconRemotes size={12} style={{ flexShrink: 0, color: "var(--sp-muted)" }} />
                    <span className="truncate">{rb.fullName}</span>
                  </button>
                  {rb.isDeviceBranch && (
                    <button
                      type="button"
                      className="sp-ref-action-btn"
                      title={tr.history.mergeIntoCurrent}
                      aria-label={`${tr.history.mergeBtn} ${rb.fullName}`}
                      onClick={() => setPendingRefAction({ kind: "merge", refName: rb.fullName })}
                      disabled={busyOp !== null}
                    >
                      {tr.history.mergeBtn}
                    </button>
                  )}
                </div>
              ))}
            </div>
          )}

          {(refs?.checkpoints ?? []).length > 0 && (
            <div className="ref-group">
              <div className="ref-group-title">{tr.history.checkpoints}</div>
              {refs!.checkpoints.map((cp) => (
                <div
                  key={cp.tagName}
                  className={`ref-row ${activeCommit?.sha === cp.commitSha ? "active" : ""}`}
                >
                  <button
                    type="button"
                    className="ref-row-btn mono"
                    onClick={() => {
                      setBranchFilter("all");
                      onSelectCommitSha(cp.commitSha);
                    }}
                    title={`${cp.tagName} (${cp.shortSha})`}
                  >
                    <IconTag size={12} style={{ flexShrink: 0, color: "var(--sp-amber-fg)" }} />
                    <span className="truncate">{cp.tagName}</span>
                  </button>
                </div>
              ))}
            </div>
          )}
        </aside>

        {/* Center SVG DAG + Bottom Inspector */}
        <div className="history-center">
          <div
            ref={commitGraphRef}
            className="commit-graph-pane"
            role="listbox"
            tabIndex={0}
            aria-label={tr.history.title}
            onKeyDown={(e) => {
              if (navigateCommitByKey(e.key)) {
                e.preventDefault();
              }
            }}
          >
            {filteredCommits.length === 0 ? (
              <div className="empty-state">
                <div className="empty-state-desc">{tr.history.noCommits}</div>
              </div>
            ) : (
              <>
                {filteredCommits.map((c, idx) => {
                  const selected = activeCommit?.sha === c.sha;
                  const dagRow = dagRows[idx];
                  const device = c.trailers["Huma-Device"] || c.authorName;
                  return (
                    <button
                      key={c.sha}
                      type="button"
                      role="option"
                      aria-selected={selected}
                      data-commit-sha={c.sha}
                      className={`commit-row ${selected ? "selected" : ""}`}
                      onClick={() => onSelectCommitSha(c.sha)}
                    >
                      {dagRow && <DagCellSvg row={dagRow} />}
                      <div
                        style={{
                          display: "flex",
                          alignItems: "center",
                          gap: 6,
                          minWidth: 0,
                          flex: 1,
                          overflow: "hidden",
                        }}
                      >
                        {c.refs.map((r) => {
                          const pill = classifyRefPill(r);
                          return (
                            <span
                              key={r}
                              className={`commit-ref-pill ${pill.kind}`}
                            >
                              {pill.label}
                            </span>
                          );
                        })}
                        <span className="truncate sp-commit-subject">{c.subject}</span>
                      </div>

                      <div className="tabular sp-commit-meta">
                        <span style={{ maxWidth: 108 }} className="truncate">
                          {device}
                        </span>
                        <span className="mono">{c.shortSha}</span>
                        <span style={{ width: 68, textAlign: "right" }}>
                          {formatRelativeTime(c.authoredAt, locale)}
                        </span>
                      </div>
                    </button>
                  );
                })}
                {hasMore && (
                  <div style={{ padding: 10, textAlign: "center" }}>
                    <button type="button" className="btn btn-sm chrome" onClick={onLoadMore}>
                      {tr.history.loadMore}
                    </button>
                  </div>
                )}
              </>
            )}
          </div>

          {/* Bottom Commit Inspector with Dual Diff Switcher */}
          <div className="commit-inspector">
            {activeCommit ? (
              <>
                <div
                  style={{
                    display: "flex",
                    flexWrap: "wrap",
                    alignItems: "flex-start",
                    justifyContent: "space-between",
                    gap: 10,
                  }}
                >
                  <div style={{ minWidth: 0, flex: 1 }}>
                    <div style={{ fontSize: 15, fontWeight: 650, color: "var(--sp-fg)" }}>
                      {activeCommit.subject}
                    </div>
                    <div
                      className="tabular"
                      style={{
                        display: "flex",
                        flexWrap: "wrap",
                        alignItems: "center",
                        gap: "4px 12px",
                        marginTop: 5,
                        fontSize: 12,
                        color: "var(--sp-muted)",
                      }}
                    >
                      <span className="mono selectable" style={{ color: "var(--sp-fg)", fontWeight: 600 }}>
                        {activeCommit.shortSha}
                      </span>
                      <span>
                        {tr.history.deviceTrailer}:{" "}
                        {activeCommit.trailers["Huma-Device"] || activeCommit.authorName}
                      </span>
                      {activeCommit.parents.length > 0 && (
                        <span>
                          {tr.history.parents}:{" "}
                          <span className="mono">
                            {activeCommit.parents.map((p) => p.slice(0, 7)).join(", ")}
                          </span>
                        </span>
                      )}
                      <span>
                        {detail?.files.length ?? activeCommit.filesCount} {tr.history.filesChanged}
                      </span>
                      <span className="sp-diff-stat-add">+{activeCommit.insertions}</span>
                      <span className="sp-diff-stat-del">-{activeCommit.deletions}</span>
                    </div>
                  </div>

                  <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                    <button
                      type="button"
                      className="btn btn-sm chrome"
                      data-kubai-trigger=""
                      onClick={() => onCopyText(activeCommit.sha)}
                    >
                      <IconCopy size={12} />
                      <span>{tr.history.copySha}</span>
                    </button>
                    <div
                      className="segmented chrome"
                      role="tablist"
                      aria-label={isZh ? "提交变更视图" : "Commit diff mode"}
                    >
                      <button
                        type="button"
                        role="tab"
                        aria-selected={diffTab === "semantic"}
                        className={`seg-btn ${diffTab === "semantic" ? "active" : ""}`}
                        onClick={() => setDiffTab("semantic")}
                      >
                        {tr.history.tabSemantic}
                      </button>
                      <button
                        type="button"
                        role="tab"
                        aria-selected={diffTab === "raw"}
                        className={`seg-btn ${diffTab === "raw" ? "active" : ""}`}
                        onClick={() => setDiffTab("raw")}
                      >
                        {tr.history.tabRaw}
                      </button>
                    </div>
                  </div>
                </div>

                {loadingDetail ? (
                  <div style={{ fontSize: 12.5, color: "var(--sp-muted)" }}>
                    {tr.history.loadingDetail}
                  </div>
                ) : diffTab === "semantic" ? (
                  <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                    <div style={{ fontSize: 12, color: "var(--sp-muted)" }}>
                      {tr.history.compareNote}
                    </div>

                    {semanticSessions.length > 0 ? (
                      <div className="list">
                        {semanticSessions.map(({ projectName, session }) => {
                          const harness =
                            session.metaAfter?.sourceHarness ??
                            session.metaBefore?.sourceHarness ??
                            "manual";
                          const isMerged = session.mergesAdded.length > 0;
                          const badgeClass = isMerged
                            ? "pill-accent"
                            : session.kind === "deleted"
                              ? "pill-red"
                              : "pill-green";
                          const badgeText = isMerged
                            ? tr.history.kindMerged
                            : session.kind === "added"
                              ? tr.history.kindAdded
                              : session.kind === "deleted"
                                ? tr.history.kindDeleted
                                : tr.history.kindModified;
                          const addedTurns = session.turns.filter((t) => t.kind === "added").length;

                          return (
                            <div
                              key={`${session.projectFingerprint}/${session.sessionSlug}`}
                              className="list-row"
                              style={{ alignItems: "flex-start", padding: "11px 14px" }}
                            >
                              <div style={{ minWidth: 0, flex: 1, display: "flex", flexDirection: "column", gap: 5 }}>
                                <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 6 }}>
                                  <span className={`pill ${badgeClass}`}>{badgeText}</span>
                                  <span className="tag-chip">
                                    <AgentIcon harness={harness} variant="bare" size={13} />
                                    <span>{getHarnessMeta(harness).displayName}</span>
                                  </span>
                                  <span className="mono" style={{ fontSize: 12, color: "var(--sp-muted)" }}>
                                    {projectName}
                                  </span>
                                  <span style={{ fontSize: 13, fontWeight: 600 }} className="truncate">
                                    {session.title}
                                  </span>
                                </div>

                                {session.mergesAdded.map((m) => (
                                  <div key={m.id} style={{ fontSize: 12, color: "var(--sp-fg-2)" }}>
                                    {m.summary} ({m.theirsBranch} → {m.oursBranch})
                                  </div>
                                ))}

                                {session.turns.length > 0 && (
                                  <div style={{ fontSize: 12, color: "var(--sp-muted)" }} className="truncate">
                                    {session.turns[session.turns.length - 1].contentPreview}
                                  </div>
                                )}

                                <div
                                  className="tabular"
                                  style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 10, fontSize: 12 }}
                                >
                                  <span className="sp-diff-stat-add">
                                    +{addedTurns || session.turns.length} {tr.sessions.turnsUnit}
                                  </span>
                                  <span style={{ color: "var(--sp-muted)" }}>
                                    {tr.sessions.artifactsHeading}:{" "}
                                    {session.artifacts.length > 0
                                      ? session.artifacts.map((a) => `${a.kind === "added" ? "+" : a.kind === "deleted" ? "-" : "~"}${a.artifactName}`).join(", ")
                                      : "0"}
                                  </span>
                                  {session.contextChanged && (
                                    <span className="tag-chip mono">context.md</span>
                                  )}
                                </div>
                              </div>

                              <button
                                type="button"
                                className="btn btn-sm chrome"
                                data-kubai-trigger=""
                                onClick={() =>
                                  onOpenSession(session.projectFingerprint, session.sessionSlug)
                                }
                              >
                                <span>{tr.history.jumpSession}</span>
                                <IconArrowUpRight size={12} />
                              </button>
                            </div>
                          );
                        })}
                      </div>
                    ) : activeCommit.sessionsTouched.length > 0 ? (
                      <div className="list">
                        {activeCommit.sessionsTouched.map((entry) => {
                          const parsed = parseSessionTouchedEntry(
                            entry,
                            activeCommit.projectsTouched[0] ?? "",
                          );
                          return (
                            <div key={entry} className="list-row">
                              <span className="mono" style={{ fontSize: 12.5 }}>
                                {entry}
                              </span>
                              <button
                                type="button"
                                className="btn btn-sm chrome"
                                data-kubai-trigger=""
                                onClick={() =>
                                  onOpenSession(parsed.projectFingerprint, parsed.sessionSlug)
                                }
                              >
                                <span>{tr.history.jumpSession}</span>
                                <IconArrowUpRight size={12} />
                              </button>
                            </div>
                          );
                        })}
                      </div>
                    ) : (
                      <div className="list" style={{ padding: "14px 16px", fontSize: 12, color: "var(--sp-muted)" }}>
                        {tr.history.noSemantic}
                      </div>
                    )}
                  </div>
                ) : (
                  /* Raw Git Diff View */
                  <div className="raw-diff-grid">
                    <div className="list">
                      {(detail?.files.length ?? 0) > 1 && (
                        <button
                          type="button"
                          className="list-row list-row-btn"
                          style={{
                            minHeight: 34,
                            padding: "6px 12px",
                            background: selectedFilePath === null ? "var(--sp-active-bg)" : undefined,
                          }}
                          onClick={() => setSelectedFilePath(null)}
                        >
                          <span style={{ fontSize: 12, fontWeight: 540 }}>
                            {tr.history.allFiles} ({detail!.files.length})
                          </span>
                        </button>
                      )}
                      {(detail?.files ?? []).map((f) => {
                        const statusColor =
                          f.status === "A"
                            ? "var(--sp-live)"
                            : f.status === "D"
                              ? "var(--sp-red)"
                              : "var(--sp-amber-fg)";
                        const shortPath = f.path.split("/").slice(-2).join("/");
                        return (
                          <button
                            key={f.path}
                            type="button"
                            className="list-row list-row-btn"
                            style={{
                              minHeight: 36,
                              padding: "6px 12px",
                              background: selectedFilePath === f.path ? "var(--sp-active-bg)" : undefined,
                            }}
                            onClick={() =>
                              setSelectedFilePath((cur) => (cur === f.path ? null : f.path))
                            }
                            title={f.path}
                          >
                            <div style={{ display: "flex", alignItems: "center", gap: 8, minWidth: 0 }}>
                              <span
                                className="mono"
                                style={{ fontWeight: 650, color: statusColor, fontSize: 12 }}
                              >
                                {f.status}
                              </span>
                              <span className="mono truncate selectable" style={{ fontSize: 12 }}>
                                {shortPath}
                              </span>
                            </div>
                            <span
                              className="mono tabular"
                              style={{ fontSize: 12, color: "var(--sp-muted)", flexShrink: 0 }}
                            >
                              {f.binary ? tr.history.binaryFile : `+${f.insertions} -${f.deletions}`}
                            </span>
                          </button>
                        );
                      })}
                    </div>

                    <div className="list" style={{ overflowX: "auto" }}>
                      {rawDiffLines.length === 0 ? (
                        <div style={{ padding: "14px 16px", fontSize: 12, color: "var(--sp-muted)" }}>
                          {tr.history.noRawDiff}
                        </div>
                      ) : (
                        <pre className="diff-pre selectable">
                          {rawDiffLines.map((line, i) => {
                            const cls = line.startsWith("@@")
                              ? "hunk"
                              : line.startsWith("diff --git") ||
                                  line.startsWith("--- ") ||
                                  line.startsWith("+++ ")
                                ? "meta"
                                : line.startsWith("+")
                                  ? "add"
                                  : line.startsWith("-")
                                    ? "del"
                                    : "";
                            return (
                              <div key={i} className={`diff-line ${cls}`}>
                                {line || " "}
                              </div>
                            );
                          })}
                        </pre>
                      )}
                    </div>
                  </div>
                )}
              </>
            ) : (
              <div className="empty-state">
                <div className="empty-state-desc">{tr.history.noCommits}</div>
              </div>
            )}
          </div>
        </div>
      </div>

      {/* Two-step confirmation modal for branch merge & switch (Error Prevention) */}
      {pendingRefAction && (
        <div
          className="sp-sh-modal-backdrop"
          role="presentation"
          onClick={(e) => {
            if (e.target === e.currentTarget && !confirmingRefOp) {
              setPendingRefAction(null);
            }
          }}
        >
          <div
            className="sp-sh-modal sp-confirm-modal"
            role="dialog"
            aria-modal="true"
            aria-labelledby="history-ref-confirm-title"
          >
            <div className="sp-sh-modal-head">
              <h2 id="history-ref-confirm-title" className="sp-sh-modal-title">
                {pendingRefAction.kind === "merge"
                  ? isZh
                    ? "确认合并分支"
                    : "Confirm branch merge"
                  : isZh
                    ? "确认切换分支"
                    : "Confirm branch switch"}
              </h2>
              <button
                type="button"
                className="icon-btn plain chrome"
                aria-label={tr.history.cancel}
                disabled={confirmingRefOp}
                onClick={() => setPendingRefAction(null)}
              >
                <IconX size={11} />
              </button>
            </div>

            <div className="sp-sh-modal-body">
              <div className="sp-sh-branch-flow">
                {pendingRefAction.kind === "merge" ? (
                  <>
                    <span className="sp-sh-branch-chip">
                      <IconBranch size={12} />
                      <span>{pendingRefAction.refName}</span>
                    </span>
                    <span aria-hidden="true">→</span>
                    <span className="sp-sh-branch-chip target">
                      <IconBranch size={12} />
                      <span>{currentBranchName}</span>
                    </span>
                  </>
                ) : (
                  <>
                    <span className="sp-sh-branch-chip">
                      <IconBranch size={12} />
                      <span>{currentBranchName}</span>
                    </span>
                    <span aria-hidden="true">→</span>
                    <span className="sp-sh-branch-chip target">
                      <IconBranch size={12} />
                      <span>{pendingRefAction.refName}</span>
                    </span>
                  </>
                )}
              </div>

              <p style={{ margin: 0 }}>
                {pendingRefAction.kind === "merge"
                  ? isZh
                    ? `将把分支 ${pendingRefAction.refName} 的提交合并到当前分支 ${currentBranchName}。合并会生成新的提交记录，原有本地对话不会丢失。`
                    : `Merge commits from ${pendingRefAction.refName} into the current branch ${currentBranchName}. A new merge commit will be created and existing local sessions remain untouched.`
                  : isZh
                    ? `将把工作区 HEAD 从 ${currentBranchName} 切换到 ${pendingRefAction.refName}，并刷新提交时间轴。`
                    : `Switch workspace HEAD from ${currentBranchName} to ${pendingRefAction.refName} and refresh the commit timeline.`}
              </p>
            </div>

            <div className="sp-sh-modal-foot">
              <button
                type="button"
                className="btn btn-sm chrome"
                disabled={confirmingRefOp}
                onClick={() => setPendingRefAction(null)}
              >
                {tr.history.cancel}
              </button>
              <button
                type="button"
                className="btn btn-sm btn-primary chrome"
                disabled={confirmingRefOp}
                onClick={() => void handleConfirmRefAction()}
              >
                {confirmingRefOp
                  ? isZh
                    ? "执行中…"
                    : "Applying…"
                  : pendingRefAction.kind === "merge"
                    ? isZh
                      ? "确认合并"
                      : "Confirm merge"
                    : isZh
                      ? "确认切换"
                      : "Confirm switch"}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
